use std::{path::{Path, PathBuf}, time::Duration};
use std::time::Instant;
use base64::{Engine, engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD}};
use ring::{rand::SystemRandom, signature::{RSA_PKCS1_SHA256, RsaKeyPair}};
use icu_normalizer::ComposingNormalizer;
use serde_json::{Value, json};

#[derive(Debug, PartialEq, Eq)]
pub struct Event {
    pub kind: &'static str,
    pub topic: String,
    pub body: String,
    pub date: Option<String>,
    pub districts: Vec<String>,
}

pub struct Firebase {
    client: reqwest::Client,
    endpoint: String,
    auth: Auth,
    release_file: &'static str,
}

type DeliveryError = Box<dyn std::error::Error + Send + Sync>;
const OAUTH_URL: &str = "https://oauth2.googleapis.com/token";

enum Auth {
    TokenFile(PathBuf),
    ServiceAccount {
        email: String,
        key: RsaKeyPair,
        token: tokio::sync::Mutex<Option<(Instant, String)>>,
    },
}

impl Firebase {
    pub fn new(project: &str, token_file: PathBuf) -> Result<Self, Box<dyn std::error::Error>> {
        if project.is_empty() || !project.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-') {
            return Err("invalid test Firebase project ID".into());
        }
        let client = reqwest::Client::builder().https_only(true)
            .redirect(reqwest::redirect::Policy::none()).timeout(Duration::from_secs(10)).build()?;
        Ok(Self { client, endpoint: format!("https://fcm.googleapis.com/v1/projects/{project}/messages:send"), auth: Auth::TokenFile(token_file), release_file: "test-android-release-push.txt" })
    }

    pub fn service_account(project: &str, path: &Path) -> Result<Self, DeliveryError> {
        let account: Value = serde_json::from_slice(&std::fs::read(path)?)?;
        if account["type"] != "service_account" || account["token_uri"] != OAUTH_URL {
            return Err("unsupported Firebase credential".into());
        }
        let email = account["client_email"].as_str().ok_or("missing service account email")?.to_owned();
        let pem = account["private_key"].as_str().ok_or("missing service account key")?;
        let der = STANDARD.decode(pem.lines().filter(|line| !line.starts_with("-----")).collect::<String>())?;
        let key = RsaKeyPair::from_pkcs8(&der).map_err(|_| "invalid service account key")?;
        let mut sender = Self::new(project, PathBuf::new()).map_err(|_| "invalid Firebase sender configuration")?;
        sender.auth = Auth::ServiceAccount { email, key, token: Default::default() };
        sender.release_file = "android-release-push.txt";
        Ok(sender)
    }

    async fn access_token(&self) -> Result<String, DeliveryError> {
        let Auth::ServiceAccount { email, key, token } = &self.auth else {
            let Auth::TokenFile(path) = &self.auth else { unreachable!() };
            return Ok(tokio::fs::read_to_string(path).await?.trim().to_owned());
        };
        let mut cached = token.lock().await;
        if let Some((expires, token)) = &*cached && *expires > Instant::now() {
            return Ok(token.clone());
        }
        let now = chrono::Utc::now().timestamp();
        let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256","typ":"JWT"}"#);
        let claims = URL_SAFE_NO_PAD.encode(json!({
            "iss":email,"scope":"https://www.googleapis.com/auth/firebase.messaging",
            "aud":OAUTH_URL,"iat":now,"exp":now+3600
        }).to_string());
        let unsigned = format!("{header}.{claims}");
        let mut signature = vec![0; key.public().modulus_len()];
        key.sign(&RSA_PKCS1_SHA256, &SystemRandom::new(), unsigned.as_bytes(), &mut signature)
            .map_err(|_| "Firebase OAuth signing failed")?;
        let assertion = format!("{unsigned}.{}", URL_SAFE_NO_PAD.encode(signature));
        let body = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer")
            .append_pair("assertion", &assertion).finish();
        let response = self.client.post(OAUTH_URL).header(reqwest::header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(body).send().await?.error_for_status()?;
        let result: Value = serde_json::from_slice(&response.bytes().await?)?;
        let access = result["access_token"].as_str().filter(|value| !value.is_empty()).ok_or("missing Firebase access token")?.to_owned();
        let seconds = result["expires_in"].as_u64().unwrap_or(3600).min(3600).saturating_sub(120);
        *cached = Some((Instant::now() + Duration::from_secs(seconds), access.clone()));
        Ok(access)
    }

    async fn submit(&self, message: Value, validate_only: bool) -> Result<(), DeliveryError> {
        let token = self.access_token().await?;
        let response = self.client.post(&self.endpoint).bearer_auth(token.trim())
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(serde_json::to_vec(&json!({"message":message,"validate_only":validate_only}))?).send().await?;
        if !response.status().is_success() { return Err(format!("FCM HTTP {}", response.status()).into()); }
        Ok(())
    }

    async fn send(&self, message: Value) -> Result<(), DeliveryError> { self.submit(message, false).await }

    pub async fn validate(&self) -> Result<(), DeliveryError> {
        self.submit(json!({"topic":"esvitlo-migration-check","data":{"type":"migration-check"}}), true).await
    }

    pub async fn watch_snapshots(&self, app: &crate::App) {
        let mut previous = std::collections::HashMap::new();
        let mut timer = tokio::time::interval(Duration::from_secs(3));
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            timer.tick().await;
            let today = chrono::Utc::now().with_timezone(&chrono_tz::Europe::Kyiv).date_naive();
            let dates = [today.to_string(), (today + chrono::TimeDelta::days(1)).to_string()];
            for entry in app.catalog["regions"].as_array().into_iter().flatten() {
                let Some(region) = entry["code"].as_str() else { continue };
                let Ok(current) = app.snapshot(region).await else { continue };
                if current["checkedAt"].is_null() { continue; }
                if let Some(before) = previous.insert(region, current.clone()) {
                    if current["checkedAt"] != before["checkedAt"] || current["current"] != before["current"] || current["emergency"] != before["emergency"] {
                        let events = push_events(&before, &current, region, &dates);
                        self.deliver(region, entry["name"].as_str().unwrap_or("єСвітло"), &events).await;
                    }
                }
            }
        }
    }

    pub async fn deliver(&self, region: &str, title: &str, events: &[Event]) {
        for event in events {
            match self.send(event_payload(event, region, title)).await {
                Ok(()) => println!("FCM accepted: {} {}", event.kind, event.topic),
                Err(error) => eprintln!("FCM delivery failed: {} {}: {error}", event.kind, event.topic),
            }
        }
    }

    pub async fn watch_releases(&self, data: &Path) {
        let mut timer = tokio::time::interval(Duration::from_secs(1800));
        let state = data.join(self.release_file);
        loop {
            timer.tick().await;
            if self.check_release(&state).await.is_err() {
                eprintln!("test FCM Android release check failed");
            }
        }
    }

    async fn check_release(&self, state: &Path) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let response = self.client.get("https://api.github.com/repos/Daniell2019UKR/esvitlo-android/releases/latest")
            .header(reqwest::header::USER_AGENT, "esvitlo-rust-test").send().await?.error_for_status()?;
        let release: Value = serde_json::from_slice(&response.bytes().await?)?;
        let Some(tag) = release["tag_name"].as_str().filter(|tag| version(tag).is_some()) else { return Ok(()) };
        let apk = format!("esvitlo-android-{}.apk", &tag[1..]);
        if release["draft"] == true || release["prerelease"] == true
            || !release["assets"].as_array().is_some_and(|assets| assets.iter().any(|a| a["state"] == "uploaded" && a["name"] == apk))
        {
            return Ok(());
        }
        match tokio::fs::read_to_string(state).await {
            Ok(previous) if version(previous.trim()) >= version(tag) => return Ok(()),
            Ok(_) => self.send(json!({
                "topic":"app-updates","data":{"type":"app-update","tag":tag},
                "android":{"priority":"NORMAL","ttl":"86400s","collapse_key":"app-update"}
            })).await?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let temp = state.with_extension("tmp");
        tokio::fs::write(&temp, tag).await?;
        tokio::fs::rename(&temp, state).await?;
        Ok(())
    }
}

fn version(tag: &str) -> Option<[u32; 3]> {
    let mut parts = tag.strip_prefix('v')?.split('.');
    let mut next = || {
        let field = parts.next()?;
        if field.is_empty() || field.len() > 5 || !field.bytes().all(|byte| byte.is_ascii_digit()) { return None; }
        field.parse().ok()
    };
    let version = [next()?, next()?, next()?];
    parts.next().is_none().then_some(version)
}

fn event_payload(event: &Event, region: &str, title: &str) -> Value {
    let mut data = json!({
        "title":title, "type":event.kind, "body":event.body.chars().take(800).collect::<String>(), "region":region,
    });
    if let Some(group) = event.topic.strip_prefix(&format!("schedule-{region}-")) {
        data["group"] = json!(group);
    }
    if !event.districts.is_empty() { data["districts"] = json!(json!(event.districts).to_string()); }
    json!({"topic":event.topic,"data":data,"android":{"priority":"HIGH","ttl":"1800s"}})
}

fn normalized(message: &Value) -> String {
    ComposingNormalizer::new_nfc().normalize(message.as_str().unwrap_or_default())
        .replace(['\u{00ad}', '\u{200b}', '\u{200c}', '\u{200d}', '\u{200e}', '\u{200f}', '\u{2060}', '\u{feff}'], "")
        .split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn push_events(before: &Value, after: &Value, region: &str, dates: &[String; 2]) -> Vec<Event> {
    let mut events = Vec::new();
    let old_notice = &before["emergency"];
    let notice = &after["emergency"];
    let active = notice["active"].as_bool();
    let previously_active = old_notice["active"].as_bool();
    if notice.is_object() && notice["stale"] != true
        && (active == Some(true) && after["emergencyRepeated"] != true && !crate::emergency::already_reported(before, notice)
            || active == Some(false) && notice["clearanceConfirmed"] == true && previously_active == Some(true))
    {
        let message = normalized(&notice["message"]);
        let old_message = normalized(&old_notice["message"]);
        let same_kind = notice["kind"] == old_notice["kind"];
        let only_narrows_districts = active == Some(true) && active == previously_active && same_kind
            && crate::emergency::only_narrows_districts(&old_message, &message);
        if !only_narrows_districts && crate::emergency::signature(notice) != crate::emergency::signature(old_notice) {
            let (kind, body) = if active == Some(true) {
                let kind = match notice["kind"].as_str() {
                    Some("unplanned") => "unplanned",
                    Some("mixed") => "mixed",
                    _ => "emergency",
                };
                (kind, if message.is_empty() { "Оператор повідомив про відключення.".into() } else { message })
            } else {
                ("clearance", "Оператор зняв попередження про відключення.".into())
            };
            let districts = crate::emergency::notice_districts(if active == Some(true) { &body } else { &old_message });
            events.push(Event { kind, topic: format!("notice-{region}"), body, date: None, districts });
        }
    }
    if !after["error"].is_null() { return events; }

    for day in after["current"]["days"].as_array().into_iter().flatten() {
        let Some(date) = day["date"].as_str().filter(|date| dates.iter().any(|d| d == date)) else { continue };
        if after["current"]["retainedDates"].as_array().is_some_and(|retained| retained.iter().any(|d| d == date)) {
            continue;
        }
        let old_day = before["current"]["days"].as_array().into_iter().flatten().find(|candidate| candidate["date"] == date);
        if old_day.is_none() && before["current"].is_null() && before["checkedAt"].is_null() {
            continue;
        }
        for (group, slots) in day["groups"].as_object().into_iter().flatten() {
            if !slots.as_array().is_some_and(|array| array.iter().any(Value::is_boolean))
                || old_day.is_some_and(|old| old["groups"][group] == *slots)
            {
                continue;
            }
            let display_date = date.split('-').rev().collect::<Vec<_>>().join("-");
            let (kind, verb) = if old_day.is_some() { ("schedule", "Оновлено") } else { ("publication", "Додано") };
            events.push(Event {
                kind, topic: format!("schedule-{region}-{group}"),
                body: format!("{verb} графік на {display_date} · черга {group}"),
                date: Some(date.to_owned()),
                districts: Vec::new(),
            });
        }
    }
    events
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use super::*;

    #[test]
    fn does_not_reannounce_a_recent_warning_after_source_changes_or_clearance() {
        let dates = ["2026-12-30".into(), "2026-12-31".into()];
        let first = crate::emergency::classify("«В Одесі діють аварійні відключення» — Укренерго, 08:52".into());
        let same = crate::emergency::classify("В Одесі діють аварійні відключення. — сайт ДТЕК".into());
        let other = crate::emergency::classify("В Одеській області діють екстрені відключення.".into());
        let clear = crate::emergency::classify("Аварійні відключення скасовано.".into());
        let mut state = json!({});
        let mut confirm = |notice: Value, minute: usize| {
            let before = state.clone();
            for minute in [minute, minute + 1] {
                crate::emergency::confirm(&mut state, notice.clone(), &format!("2026-12-30T10:{minute:02}:00Z"));
            }
            push_events(&before, &state, "o", &dates)
        };
        assert_eq!(confirm(first, 0)[0].kind, "unplanned");
        assert!(confirm(same.clone(), 3).is_empty());
        assert_eq!(confirm(other, 6)[0].kind, "emergency");
        assert_eq!(confirm(clear, 9)[0].kind, "clearance");
        assert!(confirm(same, 12).is_empty());
        assert!(push_events(&Value::Null, &state, "o", &dates).is_empty());
    }

    #[test]
    fn does_not_repeat_a_notice_when_only_the_affected_districts_shrink() {
        let dates = ["2026-12-15".into(), "2026-12-16".into()];
        let notice = |districts: &str, end: &str| json!({"emergency":{"active":true,"kind":"unplanned",
            "message": format!("Через аварію в мережі знеструмлен{districts}. Тут графіки не діють. Ремонт до {end}.")
        }});
        let wide = notice("і частково Білгород-Дністровський та Ізмаїльський райони", "18:00");
        let narrow = notice("о частково Ізмаїльський район", "18:00");
        assert!(push_events(&wide, &narrow, "o", &dates).is_empty());
        let expansion = push_events(&narrow, &wide, "o", &dates);
        assert_eq!(expansion[0].districts, ["Білгород-Дністровський", "Ізмаїльський"]);
        assert_eq!(crate::emergency::district_key("Ізмаїльському районі"), crate::emergency::district_key("Ізмаїльський"));
        assert!(crate::emergency::notice_districts("Діють екстрені відключення. Планові роботи в Подільському районі.").is_empty());
        assert_eq!(push_events(&narrow, &wide, "o", &dates).len(), 1);
        let changed_time = notice("о частково Ізмаїльський район", "19:00");
        assert_eq!(push_events(&wide, &changed_time, "o", &dates).len(), 1);
        let different_district = notice("о частково Подільський район", "18:00");
        assert_eq!(push_events(&wide, &different_district, "o", &dates).len(), 1);
    }

    #[test]
    fn announces_first_schedule_on_the_current_day_after_midnight() {
        let dates = ["2026-12-26".into(), "2026-12-27".into()];
        let before = json!({"checkedAt":"2026-12-25T22:10:00Z","error":"No schedule","current":{"days":[
            {"date":"2026-12-25","groups":{"1.1":[true]}}
        ]}});
        let after = json!({"current":{"days":[{"date":dates[0],"groups":{"1.1":[false],"1.2":[true],"2.1":[null]}}]}});
        let events = push_events(&before, &after, "o", &dates);
        assert_eq!(events.iter().map(|event| (event.kind, event.topic.as_str())).collect::<Vec<_>>(),
            [("publication", "schedule-o-1.1"), ("publication", "schedule-o-1.2")]);
        assert_eq!(events[0].date.as_deref(), Some("2026-12-26"));
        let payload = event_payload(&events[0], "o", "Odesa");
        assert_eq!(payload["data"]["type"], "publication");
        assert_eq!(payload["data"]["group"], "1.1");
        assert!(push_events(&after, &after, "o", &dates).is_empty());
        assert!(push_events(&Value::Null, &after, "o", &dates).is_empty());
        assert_eq!(push_events(&json!({"checkedAt":"2026-12-25T22:10:00Z"}), &after, "o", &dates).len(), 2);
        let retained = json!({"current":{"days":after["current"]["days"],"retainedDates":[dates[0]]}});
        assert!(push_events(&before, &retained, "o", &dates).is_empty());
    }

    #[test]
    fn previews_only_confirmed_notices_and_current_schedule_differences() {
        let dates = ["2026-12-05".into(), "2026-12-06".into()];
        let before = json!({
            "current":{"days":[{"date":dates[0],"groups":{"1.1":[true],"1.2":[false]}}]},
            "emergency":{"active":true,"kind":"emergency","message":"Відключення"}
        });
        let mut after = json!({
            "current":{"days":[
                {"date":dates[0],"groups":{"1.1":[false],"1.2":[false]}},
                {"date":dates[1],"groups":{"1.1":[true],"1.2":[null]}}
            ]},
            "emergency":{"active":false,"stale":true}
        });
        let events = push_events(&before, &after, "o", &dates);
        assert_eq!(events.iter().map(|event| event.kind).collect::<Vec<_>>(), ["schedule", "publication"]);
        assert_eq!(events[0].topic, "schedule-o-1.1");
        assert_eq!(event_payload(&events[0], "o", "Одеса")["data"]["group"], "1.1");
        after["emergency"]["stale"] = json!(false);
        after["error"] = json!("Offline");
        assert!(push_events(&before, &after, "o", &dates).is_empty());
        after["emergency"]["clearanceConfirmed"] = json!(true);
        let events = push_events(&before, &after, "o", &dates);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, "clearance");
        assert!(event_payload(&events[0], "o", "Одеса")["data"]["group"].is_null());
        assert!(version("v2.10.0") > version("v2.9.9"));
        assert_eq!(version("v3.0.0-dev"), None);
    }
}
