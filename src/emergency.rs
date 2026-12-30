use std::sync::LazyLock;

use chrono::{DateTime, TimeDelta};
use icu_normalizer::ComposingNormalizer;
use regex::Regex;
use serde_json::{Value, json};

macro_rules! pattern {
    ($expression:literal) => {{
        static PATTERN: LazyLock<Regex> = LazyLock::new(|| Regex::new($expression).unwrap());
        &*PATTERN
    }};
}

pub const DTEK: &[(&str, &str)] = &[
    ("o", "https://www.dtek-oem.com.ua/ua/shutdowns"),
    ("k", "https://www.dtek-kem.com.ua/ua/shutdowns"),
    ("kr", "https://www.dtek-krem.com.ua/ua/shutdowns"),
    ("dn", "https://www.dtek-dnem.com.ua/ua/shutdowns"),
    ("d", "https://www.dtek-dem.com.ua/ua/shutdowns"),
];

pub fn fact(html: &str) -> Option<Value> {
    let marker = pattern!(r"DisconSchedule\.fact\s*=\s*").find(html)?;
    serde_json::Deserializer::from_str(&html[marker.end()..])
        .into_iter::<Value>().next()?.ok().filter(Value::is_object)
}

fn attribute<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    pattern!(r#"(?i)\s([\w:-]+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+)))?"#)
        .captures_iter(tag)
        .find(|attr| attr[1].eq_ignore_ascii_case(name))
        .map(|attr| (2..=4).find_map(|i| attr.get(i)).map_or("", |v| v.as_str()))
}

fn decode(message: &str) -> String {
    pattern!(r"(?i)&(#x[0-9a-f]+|#\d+|[a-z]+);")
        .replace_all(message, |m: &regex::Captures<'_>| {
            let entity = m[1].to_ascii_lowercase();
            let decoded = match entity.as_str() {
                "amp" => "&", "lt" => "<", "gt" => ">", "quot" => "\"",
                "apos" => "'", "nbsp" => " ", "rsquo" => "’", "lsquo" => "‘",
                "ndash" => "–", "mdash" => "—", "hellip" => "…",
                _ => {
                    let number = entity.strip_prefix("#x").and_then(|x| u32::from_str_radix(x, 16).ok())
                        .or_else(|| entity.strip_prefix('#').and_then(|x| x.parse().ok()));
                    return number.filter(|n| *n != 0).and_then(char::from_u32)
                        .map_or_else(|| m[0].to_owned(), |c| c.to_string());
                }
            };
            decoded.to_owned()
        })
        .split_whitespace().collect::<Vec<_>>().join(" ")
}

fn attention_text(html: &str) -> Result<Option<String>, ()> {
    let mut tags = Vec::<(String, bool, bool)>::new();
    let mut text = String::new();
    for m in pattern!(r#"(?s)<!--.*?-->|<(?:[^>"']|"[^"]*"|'[^']*')*>|[^<]+"#).find_iter(html) {
        let token = m.as_str();
        if token.starts_with("<!--") { continue; }
        if let Some(name) = pattern!(r"^</\s*([\w-]+)").captures(token) {
            if let Some(index) = tags.iter().rposition(|(tag, _, _)| tag.eq_ignore_ascii_case(&name[1])) {
                if tags[index..].iter().any(|(_, _, modal)| *modal) {
                    return (tags[index].2 && !text.trim().is_empty()).then(|| Some(decode(&text))).ok_or(());
                }
                tags.truncate(index);
                text.push(' ');
            }
        } else if let Some(name) = pattern!(r"^<\s*([\w-]+)").captures(token) {
            let name = name[1].to_ascii_lowercase();
            let hidden = tags.last().is_some_and(|(_, hidden, _)| *hidden)
                || attribute(token, "hidden").is_some()
                || pattern!(r"(?i)display\s*:\s*none|visibility\s*:\s*hidden")
                    .is_match(attribute(token, "style").unwrap_or_default())
                || matches!(name.as_str(), "script" | "style" | "template" | "noscript" | "svg" | "button");
            let modal = !hidden && attribute(token, "id") == Some("modal-attention");
            let void = matches!(name.as_str(), "area" | "base" | "br" | "col" | "embed" | "hr" |
                "img" | "input" | "link" | "meta" | "param" | "source" | "track" | "wbr");
            if !void && !token.ends_with("/>") { tags.push((name, hidden, modal)); }
            text.push(' ');
        } else if tags.iter().any(|(_, _, modal)| *modal)
            && !tags.last().is_some_and(|(_, hidden, _)| *hidden)
        {
            text.push_str(token);
        }
    }
    if tags.iter().any(|(_, _, modal)| *modal) { Err(()) } else { Ok(None) }
}

pub fn extract(html: &str) -> Value {
    match attention_text(html) {
        Ok(Some(message)) if !message.is_empty() => classify(message),
        _ => unknown(),
    }
}

fn unknown() -> Value { json!({"active":null,"message":null,"areas":[]}) }

pub fn classify(message: String) -> Value {
    let declarations = pattern!(r"(?i)(уникнути|уникати|запобігти|недопущення|избежать|предотвратить)\s+(можлив\p{L}*\s+)?(екстрен\p{L}*|аварійн\p{L}*|экстрен\p{L}*|аварийн\p{L}*)\s+(відключен\p{L}*|отключен\p{L}*)").replace_all(&message, "");
    let emergency = pattern!(r"(?i)\bemergency\b|екстрен(і|их|ні|них|е|ого|ий)|экстрен(ные|ных|ное)").is_match(&declarations);
    let unplanned = pattern!(r"(?i)аварійн\p{L}*\s+(відключен\p{L}*|знеструмлен\p{L}*)|зникло\s+світло|залишил\p{L}*\s+без\s+світла|відсутн\p{L}*\s+електропостачання|знеструмлен[оіа]").is_match(&declarations);
    let active_declaration = pattern!(r"(?i)[.!?;,]|\s+(але|однак|тоді\s+як)\s+").split(&message).any(|clause| {
        let clause = pattern!(r"(?i)не\s+(діють|застосовуються|введен\p{L}*|запроваджен\p{L}*)").replace_all(clause, "");
        clause.to_lowercase().contains("відключен")
            && pattern!(r"(?i)(^|[^\p{L}])(введен\p{L}*|вводять|запроваджен\p{L}*|тривають|діють|застосовуються|продовжуються|продовжено)($|[^\p{L}])").is_match(&clause)
    });
    let cancelled = pattern!(r"(?i)(екстрен\p{L}*|аварійн\p{L}*)\s+відключен\p{L}*\s+(скасован\p{L}*|завершен\p{L}*|припинен\p{L}*|відмінен\p{L}*|не\s+(діють|застосовуються))\b|(скасован\p{L}*|завершен\p{L}*|припинен\p{L}*|відмінен\p{L}*|відбій)\s+(екстрен\p{L}*|аварійн\p{L}*)\s+відключен").is_match(&message);
    if cancelled && !active_declaration {
        return json!({"active":false,"clearanceConfirmed":true,"message":null,"areas":[]});
    }
    let restored = pattern!(r"(?i)аварійн\p{L}*\s+відключен\p{L}*\s+(скасован\p{L}*|завершен\p{L}*)|електропостачання\s+(повністю\s+)?відновлено|відновлено\s+електропостачання").is_match(&message);
    let kind = match (emergency && (!cancelled || active_declaration), unplanned && (!restored || active_declaration)) {
        (true, true) => "mixed",
        (true, false) => "emergency",
        (false, true) => "unplanned",
        (false, false) => return unknown(),
    };
    let mut areas = Vec::new();
    for area in pattern!(r"(?:^|[\s.!?])[УуВв]\s+((?:частині\s+)?[\p{L}’'ʼ-]+(?:\s+(?:та|і|й)\s+[\p{L}’'ʼ-]+|,\s*[\p{L}’'ʼ-]+)*\s+район(?:і|ах|у|ів|и))").captures_iter(&message) {
        let area = area[1].to_owned();
        if !areas.contains(&area) { areas.push(area); }
    }
    json!({"active":true,"kind":kind,"message":message,"areas":areas})
}

pub fn only_narrows_districts(before: &str, after: &str) -> bool {
    let district_sentence = pattern!(r"(?i)\bчерез аварію в мережі знеструмлен(?:о|і|ий|а)\s+частково\s+([\p{L}’'ʼ-]+(?:(?:,\s*|\s+(?:та|і|й)\s+)[\p{L}’'ʼ-]+)*)\s+район(?:и)?\.");
    let Some(old) = district_sentence.captures(before) else { return false; };
    let Some(new) = district_sentence.captures(after) else { return false; };
    let old_sentence = old.get(0).unwrap();
    let new_sentence = new.get(0).unwrap();
    if before[..old_sentence.start()] != after[..new_sentence.start()]
        || before[old_sentence.end()..] != after[new_sentence.end()..]
    {
        return false;
    }
    let districts = |list: &str| {
        let lower = list.to_lowercase();
        pattern!(r",\s*|\s+(?:та|і|й)\s+").split(&lower)
            .map(str::to_owned).collect::<std::collections::BTreeSet<_>>()
    };
    let old = districts(&old[1]);
    let new = districts(&new[1]);
    new.len() < old.len() && new.is_subset(&old)
}

pub fn notice_districts(message: &str) -> Vec<String> {
    let subject = pattern!(r"(?i)(?:знеструмлен\p{L}*\s+(?:частково\s+)?|(?:^|\s)[ув]\s+(?:частині\s+)?)(([\p{L}’'ʼ-]+)(?:(?:,\s*|\s+(?:та|і|й)\s+)[\p{L}’'ʼ-]+)*)\s+район(?:і|ах|у|ів|и)?\b");
    let outage = pattern!(r"(?i)аварі\p{L}*|екстрен\p{L}*|знеструмлен\p{L}*|відновлен\p{L}*");
    let mut districts = Vec::new();
    for sentence in message.split(['.', '!', '?']).filter(|s| outage.is_match(s)) {
        let areas = subject.captures_iter(sentence).collect::<Vec<_>>();
        if areas.is_empty() { return Vec::new(); }
        for area in areas {
            for name in pattern!(r",\s*|\s+(?:та|і|й)\s+").split(&area[1]) {
                if !districts.iter().any(|old: &String| district_key(old) == district_key(name)) {
                    districts.push(name.to_owned());
                }
            }
        }
    }
    districts
}

pub fn district_key(name: &str) -> String {
    let lower = name.to_lowercase().replace(['’', 'ʼ'], "'");
    let name = pattern!(r"\s+район(?:і|ах|у|ів|и)?$").replace(lower.trim(), "");
    pattern!(r"(ський|ського|ському|ським|ськім|ській|ську|ська|ської|ські|ських|цький|цького|цькому|цьким|цька|цької)$")
        .replace(&name, |m: &regex::Captures<'_>| m[0].chars().take(3).collect::<String>()).into_owned()
}

pub fn public_notice(notice: &Value) -> Value {
    let mut public = notice.clone();
    if let Some(text) = notice["message"].as_str() {
        let districts = notice_districts(text);
        if !districts.is_empty() { public["districts"] = json!(districts); }
    }
    public
}

pub fn signature(notice: &Value) -> Value {
    match notice["active"].as_bool() {
        Some(true) => {
            let normalized = ComposingNormalizer::new_nfc().normalize(notice["message"].as_str().unwrap_or(""));
            let normalized = normalized.replace(['\u{00ad}', '\u{200b}', '\u{200c}', '\u{200d}', '\u{200e}', '\u{200f}', '\u{2060}', '\u{feff}'], "");
            let normalized = pattern!(r"(?i)\s*[—–-]\s*(?:сайт\s+дтек|укренерго)(?:,\s*\d{1,2}:\d{2})?\.?$").replace(normalized.trim(), "");
            let text = normalized.replace(['«', '»', '“', '”', '"'], "")
                .split_whitespace().collect::<Vec<_>>().join(" ");
            json!([notice["kind"].as_str().unwrap_or("emergency"), text.trim_end_matches(['.', '!', '?']).to_lowercase()])
        }
        Some(false) if notice["clearanceConfirmed"] == true => json!("explicit-clear"),
        _ => Value::Null,
    }
}

fn recent(notice: &Value, now: &str) -> bool {
    let Some(then) = notice["checkedAt"].as_str().and_then(|at| DateTime::parse_from_rfc3339(at).ok()) else { return false; };
    DateTime::parse_from_rfc3339(now).is_ok_and(|now| (TimeDelta::zero()..TimeDelta::hours(24)).contains(&(now - then)))
}

pub fn already_reported(state: &Value, notice: &Value) -> bool {
    let key = signature(notice);
    let Some(now) = notice["checkedAt"].as_str() else { return false; };
    !key.is_null() && state["emergencySeen"].as_array().into_iter().flatten()
        .any(|entry| entry["key"] == key && recent(entry, now))
}

pub fn confirm(state: &mut Value, incoming: Value, checked_at: &str) {
    if !state["emergency"].is_object() {
        state["emergency"] = json!({"active":null,"message":null,"areas":[],"checkedAt":null,"stale":true});
    }
    if state["emergency"]["active"] == false && state["emergency"]["clearanceConfirmed"] != true {
        state["emergency"]["active"] = Value::Null;
    }
    if !state["emergencySeen"].is_array() { state["emergencySeen"] = json!([]); }
    let previous = state["emergency"].clone();
    let seen = state["emergencySeen"].as_array_mut().unwrap();
    seen.retain(|entry| recent(entry, checked_at));
    if previous["active"] == true && recent(&previous, checked_at) {
        let key = signature(&previous);
        if !seen.iter().any(|entry| entry["key"] == key) {
            seen.push(json!({"key":key,"checkedAt":previous["checkedAt"]}));
        }
    }
    let key = signature(&incoming);
    if key.is_null() {
        state["emergency"]["stale"] = json!(true);
        state["emergencyCandidate"] = Value::Null;
    } else if key == signature(&state["emergency"]) || key == state["emergencyCandidate"] {
        if key != signature(&state["emergency"]) {
            state["emergencyRepeated"] = json!(incoming["active"] == true
                && state["emergencySeen"].as_array().is_some_and(|seen| seen.iter().any(|entry| entry["key"] == key)));
            state["emergency"] = incoming;
        }
        state["emergency"]["checkedAt"] = json!(checked_at);
        state["emergency"]["stale"] = json!(false);
        state["emergencyCandidate"] = Value::Null;
        if state["emergency"]["active"] == true {
            let seen = state["emergencySeen"].as_array_mut().unwrap();
            seen.retain(|entry| entry["key"] != key);
            seen.push(json!({"key":key,"checkedAt":checked_at}));
        }
    } else {
        state["emergency"]["stale"] = json!(true);
        state["emergencyCandidate"] = key;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_published_notice_can_change_confirmed_status() {
        let html = r#"<main><div id="modal-attention" aria-hidden="true"><p>Зникло світло в частині <b>Подільського</b> району. &#8212; Роботи тривають.</p><p hidden>Старий текст</p><button>Закрити</button></div></main>"#;
        let notice = extract(html);
        assert_eq!(notice["kind"], "unplanned");
        assert_eq!(notice["areas"], json!(["частині Подільського району"]));
        assert_eq!(notice["message"], "Зникло світло в частині Подільського району. — Роботи тривають.");
        let mut state = json!({});
        confirm(&mut state, notice.clone(), "now");
        assert!(state["emergency"]["active"].is_null());
        confirm(&mut state, notice, "later");
        assert_eq!(state["emergency"]["active"], true);
        confirm(&mut state, extract("<html>Access denied</html>"), "next");
        assert_eq!(state["emergency"]["active"], true);
        assert_eq!(state["emergency"]["stale"], true);
    }

    #[test]
    fn handles_advice_cancellation_and_parallel_outages() {
        let modal = |text: &str| extract(&format!("<div id='modal-attention'>{text}</div>"));
        assert!(modal("Просимо уникнути екстрених відключень.")["active"].is_null());
        assert_eq!(modal("Екстрені відключення скасовано. Графіки знову діють.")["active"], false);
        assert_eq!(modal("У Одесі екстрені відключення тривають, а в іншому районі їх скасовано.")["active"], true);
        assert!(extract("<div id='modal-attention'>Екстрені відключення")["active"].is_null());
    }

    #[test]
    fn only_explicit_clearance_ends_an_active_warning() {
        let current = "2026-12-30T10:00:00Z";
        let later = "2026-12-30T10:03:00Z";
        let note = classify("В Одеській області діють аварійні відключення.".into());
        let mut state = json!({"emergency": note});
        for page in [
            r#"DisconSchedule.fact = {};"#,
            r#"<div id="modal-attention">Ми проводимо технічні роботи.</div>"#,
        ] {
            confirm(&mut state, extract(page), current);
            confirm(&mut state, extract(page), later);
            assert_eq!(state["emergency"]["active"], true);
            assert_eq!(state["emergency"]["stale"], true);
        }
        let clear = classify("Аварійні відключення скасовано. Графіки знову діють.".into());
        confirm(&mut state, clear.clone(), current);
        assert_eq!(state["emergency"]["active"], true);
        confirm(&mut state, clear, later);
        assert_eq!(state["emergency"]["active"], false);
        assert_eq!(state["emergency"]["clearanceConfirmed"], true);
    }
}
