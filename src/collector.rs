use std::{collections::HashMap, env, path::PathBuf, sync::{Arc, LazyLock}, time::{Duration, Instant}};

use chrono::{DateTime, NaiveDate, NaiveDateTime, SecondsFormat, TimeDelta, Utc};
use chrono_tz::Europe::Kyiv;
use serde_json::{Map, Value, json};
use crate::{SnapshotCache, emergency, notifications};
mod proxy_pool;

const MIRROR: &str = "https://koly-svitlo.web.app/v1";
const SOURCE: &str = "https://github.com/retro20201/svitlo-mirror";
const COMMUNITY: &str = "https://raw.githubusercontent.com/yaroslav2901/OE_OUTAGE_DATA/main/data";
const COMMUNITY_SOURCE: &str = "https://github.com/yaroslav2901/OE_OUTAGE_DATA";
const PULSE: &str = "https://svitlopulse.andrewboyko.name/api/";
const BACKUPS: &[(&str, &str)] = &[
    ("zhytomyr", "Zhytomyroblenergo"),
    ("zakarpattia", "Zakarpattiaoblenerho"),
    ("ivano-frankivsk", "Prykarpattiaoblenerho"),
    ("lviv", "Lvivoblenerho"),
    ("zaporizhzhia", "Zaporizhzhiaoblenergo"),
    ("poltava", "Poltavaoblenergo"),
    ("rivne", "Rivneoblenergo"),
    ("ternopil", "Ternopiloblenerho"),
    ("khmelnytskyi", "Khmelnytskoblenerho"),
    ("cherkasy", "Cherkasyoblenergo"),
    ("chernihiv", "Chernihivoblenergo"),
];
const PERIOD: Duration = Duration::from_secs(180);
const MAX_BYTES: usize = 1_000_000;
const REGIONS: &[(&str, &str)] = &[
    ("o", "odesa"), ("k", "kyiv"), ("kr", "kyiv-region"), ("dn", "dnipro"), ("d", "donetsk"),
    ("cek", "cek"), ("vinnytsia", "vinnytsia"), ("volyn", "volyn"), ("zhytomyr", "zhytomyr"),
    ("zakarpattia", "zakarpattia"), ("zaporizhzhia", "zaporizhzhia"),
    ("ivano-frankivsk", "ivano-frankivsk"), ("kirovohrad", "kirovohrad"), ("lviv", "lviv"),
    ("mykolaiv", "mykolaiv"), ("poltava", "poltava"), ("rivne", "rivne"), ("sumy", "sumy"),
    ("ternopil", "ternopil"), ("kharkiv", "kharkiv"), ("khmelnytskyi", "khmelnytskyi"),
    ("cherkasy", "cherkasy"), ("chernivtsi", "chernivtsi"), ("chernihiv", "chernihiv"),
];

type Error = Box<dyn std::error::Error + Send + Sync>;
type Incoming = (Vec<Value>, Value, &'static str);
const PROXY_RETRY: Duration = Duration::from_secs(60);

struct OfficialProxy {
    name: &'static str,
    client: reqwest::Client,
    health: Option<reqwest::Url>,
    retry_at: tokio::sync::Mutex<Option<Instant>>,
}

pub struct Collector {
    client: reqwest::Client,
    data: PathBuf,
    official: bool,
    notification_preview: bool,
    firebase: Option<Arc<notifications::Firebase>>,
    primary_pool: Option<proxy_pool::Pool>,
    official_proxies: Vec<OfficialProxy>,
    health_client: reqwest::Client,
    pulse_cache: tokio::sync::Mutex<Option<(DateTime<Utc>, Incoming)>>,
    snapshots: SnapshotCache,
}

impl Collector {
    pub fn new(data: PathBuf, official: bool, notification_preview: bool, firebase: Option<Arc<notifications::Firebase>>, snapshots: SnapshotCache) -> Result<Self, Box<dyn std::error::Error>> {
        let client = collector_client().build()?;
        let health_client = reqwest::Client::builder().no_proxy()
            .redirect(reqwest::redirect::Policy::none()).timeout(Duration::from_secs(3)).build()?;
        let mut official_proxies = Vec::new();
        for (name, proxy_env, health_env) in [
            ("openvpn", "DTEK_OPENVPN_PROXY_URL", "DTEK_OPENVPN_HEALTH_URL"),
            ("pptp", "DTEK_PROXY_URL", "DTEK_PROXY_HEALTH_URL"),
        ] {
            if !official { break; }
            let Some(url) = env::var(proxy_env).ok().filter(|url| !url.is_empty()) else { continue };
            let proxy = reqwest::Proxy::https(url.as_str()).map_err(|_| format!("invalid {proxy_env}"))?;
            let health = env::var(health_env).ok().filter(|url| !url.is_empty()).map(|url| {
                let url = reqwest::Url::parse(&url).map_err(|_| format!("invalid {health_env}"))?;
                if !matches!(url.scheme(), "http" | "https") || url.host().is_none() || !url.username().is_empty() || url.password().is_some() {
                    return Err(format!("invalid {health_env}"));
                }
                Ok(url)
            }).transpose()?;
            official_proxies.push(OfficialProxy {
                name, client: collector_client().proxy(proxy).build()?, health, retry_at: Default::default(),
            });
        }
        Ok(Self {
            client, data, official, notification_preview, firebase, snapshots, official_proxies, health_client,
            primary_pool: if official { proxy_pool::Pool::from_env()? } else { None },
            pulse_cache: tokio::sync::Mutex::new(None),
        })
    }

    pub async fn run(self) {
        let collector = std::sync::Arc::new(self);
        let mut token = tokio::time::interval(PERIOD);
        token.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            token.tick().await;
            let index = match collector.read(MIRROR, "index").await {
                Ok(index) if index["regions"].is_array() => index,
                Ok(_) => { eprintln!("mirror index: invalid schema"); Value::Null }
                Err(error) => { eprintln!("mirror index: {error}"); Value::Null }
            };
            let refresh = Utc::now() + TimeDelta::seconds(PERIOD.as_secs() as i64);
            let mut success = 0;
            let mut attempted = 0;
            let mut jobs = tokio::task::JoinSet::new();
            let cycle_started = std::time::Instant::now();
            for &(region, id) in REGIONS {
                    if region == "d" && !collector.official { continue; }
                    attempted += 1;
                    let entry = index["regions"].as_array().into_iter().flatten().find(|entry| entry["id"] == id);
                    let available = entry.is_none_or(|entry| {
                        entry["stale"] != true && (region == "poltava" || entry["hasSchedule"] != false || entry["emergencySignal"] == true)
                    });
                    let collector = collector.clone();
                    jobs.spawn(async move {
                        match collector.poll(region, id, available, refresh).await {
                            Ok(()) => true,
                            Err(error) => { eprintln!("schedule {region}: {error}"); false }
                        }
                    });
                    if jobs.len() == 4
                        && let Some(result) = jobs.join_next().await {
                        success += count_success(result);
                    }
            }
            while let Some(result) = jobs.join_next().await {
                success += count_success(result);
            }
            println!("schedule cycle: {success}/{attempted} regions accepted");
            println!("schedule cycle duration: {} ms", cycle_started.elapsed().as_millis());
        }
    }

    async fn read(&self, base: &str, id: &str) -> Result<Value, Error> {
        Ok(serde_json::from_slice(&self.read_bytes(&format!("{base}/{id}.json")).await?)?)
    }

    async fn read_bytes(&self, url: &str) -> Result<Vec<u8>, Error> {
        Self::response_bytes(self.client.get(url).send().await?, MAX_BYTES).await
    }

    async fn read_official(&self, url: &'static str, mut accept: impl FnMut(&[u8]) -> bool) -> Result<(), Error> {
        if let Some(pool) = &self.primary_pool {
            for (route, client) in pool.routes().await {
                match self.try_official(url, "proxy-pool", &client).await? {
                    Some(body) if accept(&body) => return Ok(()),
                    Some(_) => eprintln!("official source {url}: route=proxy-pool no usable schedule action=next-route"),
                    None => pool.cooldown(route).await,
                }
            }
        }
        for proxy in self.official_proxies.iter().map(Some).chain(std::iter::once(None)) {
            if let Some(proxy) = proxy && !proxy.ready(&self.health_client).await {
                continue;
            }
            let client = proxy.map_or(&self.client, |proxy| &proxy.client);
            let route = proxy.map_or("direct", |proxy| proxy.name);
            match self.try_official(url, route, client).await? {
                Some(body) if accept(&body) => return Ok(()),
                Some(_) => eprintln!("official source {url}: route={route} no usable schedule action=next-route"),
                None => if let Some(proxy) = proxy { proxy.cooldown().await; },
            }
        }
        Err("official routes unavailable".into())
    }

    async fn try_official(&self, url: &'static str, route: &str, client: &reqwest::Client) -> Result<Option<Vec<u8>>, Error> {
        let response = match client.get(url).send().await {
            Ok(response) => response,
            Err(error) => {
                let phase = if error.is_connect() && route != "direct" { "proxy-connect" }
                    else if error.is_connect() { "direct-connect" } else { "transport" };
                eprintln!("official source {url}: route={route} phase={phase} timeout={} action=next-route", error.is_timeout());
                return Ok(None);
            }
        };
        let status = response.status();
        println!("official source {url}: route={route} HTTP {}", status.as_u16());
        if status.as_u16() == 403 || status.is_server_error() || status.is_redirection() { return Ok(None); }
        match Self::response_bytes(response, 4 * MAX_BYTES).await {
            Ok(body) => Ok(Some(body)),
            Err(_) if status.is_success() => {
                eprintln!("official source {url}: {route} response body unavailable");
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    async fn response_bytes(mut response: reqwest::Response, limit: usize) -> Result<Vec<u8>, Error> {
        if !response.status().is_success() { return Err(format!("HTTP {}", response.status().as_u16()).into()); }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            if chunk.len() > limit - bytes.len() { return Err("response exceeds size limit".into()); }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }

    async fn read_vinnytsia(&self, now: DateTime<Utc>) -> Result<Incoming, Error> {
        let mut cache = self.pulse_cache.lock().await;
        let dates = current_dates(now);
        if let Some((at, incoming)) = &*cache {
            if now - *at < TimeDelta::minutes(10) && current_dates(*at) == dates {
                return if incoming.0.is_empty() { Err("regional Vinnytsia source unavailable".into()) } else { Ok(incoming.clone()) };
            }
        }
        let mut days = Vec::new();
        let mut revision = None;
        for date in dates {
            let mut groups = Map::new();
            for group_number in 1..=6 {
                let mut jobs = tokio::task::JoinSet::new();
                for sub in 1..=2 {
                    let client = self.client.clone();
                    let date = date.clone();
                    let group = format!("{group_number}.{sub}");
                    jobs.spawn(async move {
                        let url = format!("{PULSE}v1/history/plan/vinnytsiaoblenergo/{group}?date={date}");
                        let response = client.get(url).send().await.ok()?;
                        let bytes = Self::response_bytes(response, MAX_BYTES).await.ok()?;
                        let payload: Value = serde_json::from_slice(&bytes).ok()?;
                        let schedule = &payload["schedule"];
                        let slots = pulse_slots(schedule, &date, &group)?;
                        let update = schedule["source_updated_at"].as_str()
                            .and_then(|v| DateTime::parse_from_rfc3339(v).ok()).map(|v| v.to_utc());
                        Some((group, slots, update))
                    });
                }
                while let Some(result) = jobs.join_next().await {
                    if let Ok(Some((group, slots, update))) = result {
                        revision = revision.max(update);
                        groups.insert(group, json!(slots));
                    }
                }
            }
            if !groups.is_empty() { days.push(json!({"date":date,"groups":groups})); }
        }
        let incoming = (days, json!(revision.map(iso)), PULSE);
        *cache = Some((now, incoming.clone()));
        if incoming.0.is_empty() { Err("regional Vinnytsia source unavailable".into()) } else { Ok(incoming) }
    }

    async fn poll(&self, region: &str, id: &str, available: bool, refresh: DateTime<Utc>) -> Result<(), Error> {
        let snapshot = self.data.join(format!("state-{region}.json"));
        let mut state = match tokio::fs::read(&snapshot).await {
            Ok(content) => serde_json::from_slice::<Value>(&content)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => json!({}),
            Err(error) => return Err(error.into()),
        };
        if !state.is_object() || state["current"]["region"].as_str().is_some_and(|code| code != region) {
            return Err("invalid snapshot".into());
        }
        let before = (self.notification_preview || self.firebase.is_some()).then(|| state.clone());
        let official_url = self.official.then(|| {
            emergency::DTEK.iter().find(|(code, _)| *code == region).map(|(_, url)| *url)
        }).flatten();
        let checked_at = Utc::now();
        let mut official = None;
        let mut unpublished = false;
        let mut unconfirmed = None;
        let mut notice = Value::Null;
        if let Some(url) = official_url {
            if let Err(error) = self.read_official(url, |page| {
                let Some(schedule) = official_schedule(region, id, page, url, checked_at, &mut notice) else { return false; };
                if schedule.0.is_empty() {
                    unpublished = true;
                    return false;
                }
                if confirms_schedule(&state, region, &schedule, checked_at) {
                    official = Some(schedule);
                    return true;
                }
                unconfirmed.get_or_insert(schedule);
                false
            }).await {
                eprintln!("official source {region}: {error}");
            }
        }
        let incoming = if let Some(schedule) = official {
            Ok(schedule)
        } else if available && region != "d" {
            self.read(MIRROR, id).await.and_then(|payload| {
                if notice["active"].is_null() && payload["regionId"] == id && payload["meta"]["schemaVersion"] == "1.0.0" {
                    notice = mirror_notice(&payload, checked_at);
                }
                let schedule = feed(region, id, &payload, SOURCE, checked_at)?;
                if official_url.is_some() && !confirms_schedule(&state, region, &schedule, checked_at) {
                    let incoming = revision(&schedule.1);
                    let saved = revision(&state["current"]["sourceUpdatedAt"]);
                    let mirrored_at = payload["mirroredAt"].as_str().and_then(|at| DateTime::parse_from_rfc3339(at).ok());
                    eprintln!("schedule {region}: mirror did not confirm the saved graph (incoming={incoming:?}, saved={saved:?}, mirrored_at={mirrored_at:?})");
                    if let Some(pending) = unconfirmed.take() { return Ok(pending); }
                }
                Ok(schedule)
            })
        } else { Err("no fresh schedule in mirror index".into()) };
        let incoming = incoming.or_else(|error| unconfirmed.ok_or(error));
        let incoming = match (incoming, BACKUPS.iter().find(|(code, _)| *code == region)) {
            (Err(primary), Some((_, id))) => self.read(COMMUNITY, id).await
                .and_then(|payload| feed(region, id, &payload, COMMUNITY_SOURCE, Utc::now()))
                .map_err(|backup| format!("mirror: {primary}; community: {backup}").into()),
            (incoming, _) => incoming,
        };
        let incoming = if incoming.is_err() && region == "vinnytsia" {
            self.read_vinnytsia(checked_at).await
        } else { incoming };
        if state["emergency"].is_object() || !notice["active"].is_null() || official_url.is_some() {
            emergency::confirm(&mut state, notice, &iso(checked_at));
        }
        let now = Utc::now();
        state["checkedAt"] = json!(iso(now));
        state["api"] = json!({
            "endpoint":"/api/v1/schedules","refreshIntervalSeconds":PERIOD.as_secs(),"nextRefreshAt":iso(refresh)
        });
        state.as_object_mut().unwrap().remove("unpublishedDate");
        let result = match incoming {
            Ok((days, update, source)) => {
                if apply(&mut state, region, days, update, source, now) {
                    state["lastSuccess"] = json!(iso(now));
                    state["error"] = Value::Null;
                    if source == COMMUNITY_SOURCE { println!("schedule {region}: community backup accepted"); }
                    Ok(())
                } else {
                    state["error"] = json!(schedule_error(&state, now, "Джерело не підтвердило актуальність графіка."));
                    Err("schedule revision not confirmed".into())
                }
            }
            Err(_) if unpublished && checked_at.with_timezone(&Kyiv).date_naive() == now.with_timezone(&Kyiv).date_naive()
                && !has_saved_schedule(&state, now) => {
                state["unpublishedDate"] = json!(current_dates(now)[0]);
                state["error"] = Value::Null;
                Ok(())
            }
            Err(error) => {
                state["error"] = json!(schedule_error(&state, now, "Джерело тимчасово недоступне."));
                Err(error)
            }
        };
        let temp = snapshot.with_extension("tmp");
        tokio::fs::write(&temp, serde_json::to_vec(&state)?).await?;
        {
            let mut cache = self.snapshots.lock().await;
            tokio::fs::rename(&temp, &snapshot).await?;
            cache.remove(region);
        }
        if let Some(before) = before {
            let events = notifications::push_events(&before, &state, region, &current_dates(now));
            if self.notification_preview {
                for event in &events {
                    println!("notification preview: FCM {} {}", event.kind, event.topic);
                }
            }
            if let Some(firebase) = &self.firebase {
                static CATALOG: LazyLock<Value> = LazyLock::new(|| serde_json::from_str(include_str!("../regions.json")).unwrap());
                let title = CATALOG["regions"].as_array().into_iter().flatten().find(|entry| entry["code"] == region)
                    .and_then(|entry| entry["name"].as_str()).unwrap_or("єСвітло");
                firebase.deliver(region, title, &events).await;
            }
        }
        result
    }
}

fn collector_client() -> reqwest::ClientBuilder {
    reqwest::Client::builder().no_proxy().https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(8))
        .user_agent(concat!("esvitlo-rust/",env!("CARGO_PKG_VERSION")))
}

impl OfficialProxy {
    async fn ready(&self, client: &reqwest::Client) -> bool {
        let mut retry = self.retry_at.lock().await;
        if retry.is_some_and(|at| at > Instant::now()) { return false; }
        let Some(health) = &self.health else { return true };
        let healthy = async {
            let response = client.get(health.clone()).send().await.ok()?;
            let body = Collector::response_bytes(response, 4096).await.ok()?;
            let status: Value = serde_json::from_slice(&body).ok()?;
            (status["healthy"] == true).then_some(())
        }.await.is_some();
        if !healthy {
            *retry = Some(Instant::now() + PROXY_RETRY);
            eprintln!("official proxy {}: health check failed", self.name);
        }
        healthy
    }

    async fn cooldown(&self) {
        *self.retry_at.lock().await = Some(Instant::now() + PROXY_RETRY);
    }
}

fn count_success(result: Result<bool, tokio::task::JoinError>) -> usize {
    match result {
        Ok(success) => usize::from(success),
        Err(error) => {
            eprintln!("mirror worker: {error}");
            0
        }
    }
}

fn has_saved_schedule(state: &Value, now: DateTime<Utc>) -> bool {
    let dates = current_dates(now);
    state["current"]["days"].as_array().is_some_and(|days| {
        days.iter().any(|day| dates.iter().any(|date| day["date"] == *date))
    })
}

fn schedule_error(state: &Value, now: DateTime<Utc>, context: &str) -> String {
    let detail = if has_saved_schedule(state, now) { "Показуємо останній збережений графік." } else { "Актуального збереженого графіка немає." };
    format!("{context} {detail}")
}

fn feed(region: &str, id: &str, payload: &Value, source: &'static str, now: DateTime<Utc>) -> Result<Incoming, Error> {
    if source == SOURCE && (payload["regionId"] != id || payload["meta"]["schemaVersion"] != "1.0.0") {
        return Err("unexpected feed identity or version".into());
    }
    let days = normalize(region, &payload["fact"], now);
    if days.is_empty() { return Err("no current schedule in feed".into()); }
    Ok((days, payload["fact"]["update"].clone(), source))
}

fn official_schedule(region: &str, id: &str, page: &[u8], url: &'static str, now: DateTime<Utc>, notice: &mut Value) -> Option<Incoming> {
    let html = std::str::from_utf8(page).ok()?;
    if notice["active"].is_null() {
        *notice = emergency::extract(html);
    }
    let fact = emergency::fact(html)?;
    let empty = fact["data"].as_array().is_some_and(Vec::is_empty)
        || fact["data"].as_object().is_some_and(Map::is_empty);
    let today = fact["today"].as_i64().and_then(|epoch| DateTime::from_timestamp(epoch, 0));
    if empty && today.is_some_and(|date| date.with_timezone(&Kyiv).date_naive() == now.with_timezone(&Kyiv).date_naive()) {
        return Some((Vec::new(), fact["update"].clone(), url));
    }
    feed(region, id, &json!({"fact": fact}), url, now).ok()
}

fn mirror_notice(payload: &Value, now: DateTime<Utc>) -> Value {
    let mirrored = payload["mirroredAt"].as_str().and_then(|text| DateTime::parse_from_rfc3339(text).ok());
    let fresh = mirrored.is_some_and(|at| (TimeDelta::zero()..TimeDelta::hours(2)).contains(&(now - at.to_utc())));
    let today = now.with_timezone(&Kyiv).date_naive();
    let reported = payload["fact"]["emergency"].as_array().is_some_and(|dates| {
        dates.iter().filter_map(Value::as_i64).filter_map(|epoch| DateTime::from_timestamp(epoch, 0))
            .any(|at| at.with_timezone(&Kyiv).date_naive() == today)
    });
    if fresh && reported && let Some(note) = payload["fact"]["emergencyNote"].as_str().map(str::trim).filter(|note| !note.is_empty()) {
        let notice = emergency::classify(note.chars().take(1000).collect());
        if notice["active"] == true { return notice; }
    }
    Value::Null
}

fn pulse_slots(schedule: &Value, date: &str, group: &str) -> Option<Vec<Value>> {
    if schedule["operator_id"] != "vinnytsiaoblenergo" || schedule["group_code"] != group || schedule["date"] != date
        || schedule["status"] != "applies"
    {
        return None;
    }
    let day = NaiveDate::parse_from_str(date, "%Y-%m-%d").ok()?;
    let minutes = |value: &Value| {
        let text = value.as_str()?;
        DateTime::parse_from_rfc3339(text).ok()?;
        let date = NaiveDate::parse_from_str(text.get(..10)?, "%Y-%m-%d").ok()?;
        let hours = text.get(11..13)?.parse::<i64>().ok()?;
        let minutes = text.get(14..16)?.parse::<i64>().ok()?;
        Some((date - day).num_days() * 1440 + hours * 60 + minutes)
    };
    let mut slots = vec![json!(true);48];
    for interval in schedule["slots"].as_array()? {
        let start = minutes(&interval["start"])?;
        let end = minutes(&interval["end"])?;
        if start < 0 || end > 1440 || start >= end { return None; }
        for i in start / 30..(end + 29) / 30 {
            slots[i as usize] = if interval["kind"] == "off" && start <= i * 30 && end >= (i + 1) * 30 {
                json!(false)
            } else { Value::Null };
        }
    }
    Some(slots)
}

#[cfg(test)]
mod source_tests {
    use super::*;

    #[test]
    fn vinnytsia_keeps_partial_slots_unknown_and_rejects_other_groups() {
        let schedule = json!({
            "operator_id":"vinnytsiaoblenergo","group_code":"2.1","date":"2026-12-05","status":"applies",
            "slots":[{"kind":"off","start":"2026-12-05T00:10:00+02:00","end":"2026-12-05T01:00:00+02:00"}]
        });
        let slots = pulse_slots(&schedule, "2026-12-05", "2.1").unwrap();
        assert_eq!(slots[..3], [Value::Null, json!(false), json!(true)]);
        assert!(pulse_slots(&schedule, "2026-12-05", "2.2").is_none());
    }

    #[test]
    fn mirror_notice_requires_fresh_report_and_operator_pause_respects_retry_after() {
        let now: DateTime<Utc> = "2026-12-05T10:00:00Z".parse().unwrap();
        let mut data = json!({"mirroredAt":"2026-12-05T09:00:00Z","fact":{
            "emergency":[now.timestamp()],"emergencyNote":"У районі тривають екстрені відключення."
        }});
        assert_eq!(mirror_notice(&data, now)["active"], true);
        data["mirroredAt"] = json!("2026-12-05T06:00:00Z");
        assert!(mirror_notice(&data, now).is_null());
    }
}

fn iso(date: DateTime<Utc>) -> String { date.to_rfc3339_opts(SecondsFormat::Millis, true) }

fn current_dates(now: DateTime<Utc>) -> [String;2] {
    let date = now.with_timezone(&Kyiv).date_naive();
    [date.to_string(), (date + TimeDelta::days(1)).to_string()]
}

fn normalize(region: &str, fact: &Value, now: DateTime<Utc>) -> Vec<Value> {
    let dates = current_dates(now);
    let convert_date = |epoch| -> Option<String> {
        let date = DateTime::from_timestamp(epoch, 0)?.with_timezone(&Kyiv).date_naive().to_string();
        dates.contains(&date).then_some(date)
    };
    let mut normalized = std::collections::BTreeMap::<String,Map<String, Value>>::new();
    if let Some(days) = fact["data"].as_object() {
        for (epoch, data) in days {
            let Some(date) = epoch.parse().ok().and_then(convert_date) else { continue; };
            let Some(data) = data.as_object() else { continue; };
            let groups = data.iter().filter_map(|(key, hours)| {
                let name = key.strip_prefix("GPV").filter(|name| valid_group(name)).or_else(|| {
                    (region == "chernivtsi" && key.strip_prefix("CV")
                        .is_some_and(|number| (1..=12).any(|i| number == i.to_string()))).then_some(key.as_str())
                })?;
                if region == "dn" && name.starts_with("100") { return None; }
                let slots = (1..=24).flat_map(|hour| hour_slots(hours.get(hour.to_string()).and_then(Value::as_str),region))
                    .collect::<Vec<_>>();
                slots.iter().any(Option::is_some).then(|| (name.to_owned(),json!(slots)))
            }).collect::<Map<_,_>>();
            if !groups.is_empty() { normalized.insert(date, groups); }
        }
    }
    if region == "poltava" {
        for value in fact["quiet"].as_array().into_iter().flatten() {
            let Some(date) = value.as_i64().or_else(|| value.as_str()?.parse().ok()).and_then(convert_date) else { continue; };
            normalized.entry(date).or_insert_with(|| (1..=6)
                .flat_map(|i| [format!("{i}.1"),format!("{i}.2")])
                .map(|name| (name,json!(vec![true;48]))).collect());
        }
    }
    normalized.into_iter().map(|(date, groups)| json!({"date":date,"groups":groups})).collect()
}

fn valid_group(name: &str) -> bool {
    name.split_once('.').is_some_and(|(group, sub)| {
        [group, sub].iter().all(|value| (1..=2).contains(&value.len()) && !value.starts_with('0')
            && value.bytes().all(|byte| byte.is_ascii_digit()))
    })
}

fn hour_slots(state: Option<&str>, region: &str) -> [Option<bool>; 2] {
    let on = Some(true);
    let off = Some(false);
    let possible = (region == "mykolaiv").then_some(true);
    match state {
        Some("yes") => [on, on],
        Some("no") => [off, off],
        Some("second") => [on, off],
        Some("first") => [off, on],
        Some("maybe") => [possible, possible],
        Some("mfirst") => [possible, on],
        Some("msecond") => [on, possible],
        _ => [None, None],
    }
}

fn revision(value: &Value) -> Option<NaiveDateTime> {
    let text = value.as_str()?.trim();
    if let Ok(parsed) = DateTime::parse_from_rfc3339(text) {
        return Some(parsed.with_timezone(&Kyiv).naive_local());
    }
    ["%d.%m.%Y %H:%M:%S", "%d.%m.%Y %H:%M", "%d.%m.%Y, %H:%M"]
        .iter().find_map(|format| NaiveDateTime::parse_from_str(text,format).ok())
}

// DTEK can create an all-on tomorrow before publishing its real schedule.
fn provisional_tomorrow(region: &str, day: &Value, update: &Value, now: DateTime<Utc>) -> bool {
    let today = now.with_timezone(&Kyiv).date_naive();
    if !emergency::DTEK.iter().any(|(code, _)| *code == region)
        || day["date"] != (today + TimeDelta::days(1)).to_string() { return false; }
    let Some(groups) = day["groups"].as_object() else { return false; };
    let all_on = !groups.is_empty() && groups.values().all(|slots| slots.as_array()
        .is_some_and(|slots| slots.len() == 48 && slots.iter().all(|value| *value == Value::Bool(true))));
    // An all-on first publication needs an evening source revision, not just the clock reaching evening.
    all_on && revision(update).is_none_or(|at| at.date() != today || at.time() < chrono::NaiveTime::from_hms_opt(23, 59, 0).unwrap())
}

fn accepts_candidate(state: &Value, region: &str, day: &Value, saved: Option<&Value>, update: &Value, now: DateTime<Utc>) -> bool {
    let Some(saved) = saved else { return !provisional_tomorrow(region, day, update, now); };
    let date = day["date"].as_str().unwrap_or_default();
    let old_version = state["mirrorVersions"].get(date).unwrap_or(&state["current"]["sourceUpdatedAt"]);
    match (revision(old_version), revision(update)) {
        (Some(old), Some(new)) => new > old || day == saved && new == old,
        (Some(_), None) => day == saved,
        (_, Some(_)) => true,
        (None, None) => day == saved || state["mirrorPending"].get(date) == Some(day),
    }
}

fn confirms_schedule(state: &Value, region: &str, (days, update, _): &Incoming, now: DateTime<Utc>) -> bool {
    let old_days = state["current"]["days"].as_array().map(Vec::as_slice).unwrap_or_default();
    current_dates(now).iter().any(|date| {
        let saved = old_days.iter().find(|day| day["date"] == *date);
        days.iter().find(|day| day["date"] == *date)
            .is_some_and(|day| accepts_candidate(state, region, day, saved, update, now))
    })
}

fn apply(state: &mut Value, region: &str, days: Vec<Value>, update: Value, source: &str, now: DateTime<Utc>) -> bool {
    let old = &state["current"];
    let old_days = old["days"].as_array().map(Vec::as_slice).unwrap_or_default();
    let previous_versions = &state["mirrorVersions"];
    let mut versions = Map::new();
    let mut pending = Map::new();
    let mut retained = Vec::new();
    let mut merged = Vec::new();
    let mut accepted = false;
    for date in current_dates(now) {
        let old_version = previous_versions.get(&date).unwrap_or(&old["sourceUpdatedAt"]);
        let saved = old_days.iter().find(|day| day["date"] == date);
        let candidate = days.iter().find(|day| day["date"] == date);
        if let Some(candidate) = candidate.filter(|day| accepts_candidate(state, region, day, saved, &update, now)) {
            accepted = true;
            versions.insert(date, if !update.is_null() { update.clone() } else { old_version.clone() });
            merged.push(candidate.clone());
        } else if let Some(saved) = saved {
            if let Some(candidate) = candidate.filter(|_| revision(old_version).is_none() && revision(&update).is_none()) {
                pending.insert(date.clone(), candidate.clone());
            }
            versions.insert(date.clone(), old_version.clone());
            retained.push(date);
            merged.push(saved.clone());
        }
    }
    if !merged.is_empty() {
        let provenance = if accepted { json!(source) } else { old["dataSource"].clone() };
        let published = if accepted { update } else { old["sourceUpdatedAt"].clone() };
        let changed = old_days != merged.as_slice();
        let received = if changed || old["receivedAt"].is_null() { json!(iso(now)) } else { old["receivedAt"].clone() };
        if changed { state["previous"] = state["current"].clone(); }
        state["current"] = json!({
            "region":region,"days":merged,"retainedDates":retained,"receivedAt":received,
            "sourceUpdatedAt":published,"dataSource":provenance
        });
    }
    state["mirrorVersions"] = json!(versions);
    state["mirrorPending"] = json!(pending);
    accepted
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> DateTime<Utc> { "2026-12-04T12:00:00Z".parse().unwrap() }

    #[test]
    fn official_route_requires_a_parseable_current_schedule() {
        let url = "https://www.dtek-oem.com.ua/ua/shutdowns";
        let mut notice = Value::Null;
        assert!(official_schedule("o", "odesa", b"<html>Challenge</html>", url, now(), &mut notice).is_none());
        let fact = json!({"update":"04.12.2026 14:00","data":{
            now().timestamp().to_string():{"GPV1.1":{"1":"no"}}
        }});
        let body = format!("DisconSchedule.fact = {fact};");
        let (days, update, _) = official_schedule("o", "odesa", body.as_bytes(), url, now(), &mut notice).unwrap();
        assert_eq!(days[0]["groups"]["1.1"][0], false);
        assert_eq!(update, "04.12.2026 14:00");
    }

    #[test]
    fn distinguishes_an_explicitly_empty_dtek_feed_from_unusable_responses() {
        let url = "https://www.dtek-oem.com.ua/ua/shutdowns";
        let parse = |data: Value, date: i64| {
            let page = format!("DisconSchedule.fact = {};", json!({"data":data,"today":date}));
            official_schedule("o", "odesa", page.as_bytes(), url, now(), &mut Value::Null)
        };
        assert!(parse(json!([]), now().timestamp()).unwrap().0.is_empty());
        assert!(parse(json!({}), now().timestamp()).unwrap().0.is_empty());
        assert!(parse(json!([]), (now() - TimeDelta::days(1)).timestamp()).is_none());
        assert!(parse(json!(null), now().timestamp()).is_none());
        assert!(parse(json!({"unknown":{}}), now().timestamp()).is_none());
    }

    #[test]
    fn outdated_route_cannot_end_the_official_search() {
        let day = json!({"date":"2026-12-04","groups":{"1.1":[false]}});
        let version = json!("04.12.2026 13:00");
        let mut state = json!({"current":{"days":[day.clone()],"sourceUpdatedAt":version}});
        let older = (vec![day.clone()], json!("04.12.2026 12:00"), SOURCE);
        assert!(!confirms_schedule(&state, "o", &older, now()));
        assert!(!apply(&mut state, "o", older.0, older.1, older.2, now()));
        let later = (vec![day], json!("04.12.2026 14:00"), "https://www.dtek-oem.com.ua/ua/shutdowns");
        assert!(confirms_schedule(&state, "o", &later, now()));
        assert!(apply(&mut state, "o", later.0, later.1, later.2, now()));
    }

    #[test]
    fn normalizes_slots_and_operator_specific_groups() {
        let payload = json!({"data":{"1796335200":{
            "CV1":{"1":"second","2":"mfirst"},"CV13":{"1":"no"},"GPV1.0":{"1":"no"}
        }}});
        let days = normalize("chernivtsi",&payload,now());
        assert_eq!(days[0]["date"],"2026-12-04");
        assert_eq!(&days[0]["groups"]["CV1"].as_array().unwrap()[..4], &[json!(true),json!(false),Value::Null,json!(true)]);
        assert!(days[0]["groups"].get("CV13").is_none());
        assert!(days[0]["groups"].get("1.0").is_none());
    }

    #[test]
    fn never_replaces_a_newer_version_and_confirms_undated_changes() {
        let date = "2026-12-04";
        let day = |on| json!({"date":date,"groups":{"1.1":[on]}});
        let mut state = json!({});
        assert!(apply(&mut state,"o",vec![day(true)],json!("04.12.2026 11:00"),SOURCE,now()));
        assert!(!apply(&mut state,"o",vec![day(false)],json!("04.12.2026 10:00"),COMMUNITY_SOURCE,now()));
        assert_eq!(state["current"]["days"][0],day(true));
        assert_eq!(state["current"]["dataSource"],SOURCE);
        assert_eq!(state["current"]["sourceUpdatedAt"],"04.12.2026 11:00");
        let mut unversioned = json!({});
        assert!(apply(&mut unversioned,"o",vec![day(true)],Value::Null,SOURCE,now()));
        assert!(!apply(&mut unversioned,"o",vec![day(false)],Value::Null,COMMUNITY_SOURCE,now()));
        assert!(apply(&mut unversioned,"o",vec![day(false)],Value::Null,COMMUNITY_SOURCE,now()));
        assert_eq!(unversioned["current"]["days"][0], day(false));
        assert_eq!(unversioned["previous"]["days"][0], day(true));
    }

    #[test]
    fn dtek_tomorrow_requires_confirmed_publication() {
        let today = json!({"date":"2026-12-04","groups":{"1.1":vec![true;48]}});
        let green = json!({"date":"2026-12-05","groups":{"1.1":vec![true;48],"1.2":vec![true;48]}});
        let mut outage = green.clone(); outage["groups"]["1.1"][16] = json!(false);
        let mut state = json!({});
        let morning: DateTime<Utc> = "2026-12-04T06:51:00Z".parse().unwrap();
        let evening: DateTime<Utc> = "2026-12-04T19:08:00Z".parse().unwrap();
        let early = json!("04.12.2026 08:47");
        assert!(apply(&mut state,"o",vec![today.clone(),green.clone()],early.clone(),SOURCE,morning));
        assert_eq!(state["current"]["days"],json!([today.clone()]));
        assert!(apply(&mut state,"o",vec![today.clone(),green.clone()],early.clone(),SOURCE,evening));
        assert_eq!(state["current"]["days"],json!([today.clone()]));
        let before = state.clone();
        assert!(apply(&mut state,"o",vec![today.clone(),outage.clone()],json!("04.12.2026 21:03"),SOURCE,evening));
        assert_eq!(notifications::push_events(&before,&state,"o",&current_dates(evening))[0].kind,"publication");
        assert!(apply(&mut state,"o",vec![today.clone(),green.clone()],json!("04.12.2026 21:10"),SOURCE,evening));
        assert_eq!(state["current"]["days"],json!([today.clone(),green.clone()]));
        let mut early_cancellation = json!({});
        assert!(apply(&mut early_cancellation,"o",vec![today.clone(),outage],json!("04.12.2026 08:40"),SOURCE,morning));
        assert!(apply(&mut early_cancellation,"o",vec![today.clone(),green.clone()],early.clone(),SOURCE,morning));
        assert!(apply(&mut early_cancellation,"o",vec![today.clone(),green.clone()],early, SOURCE,morning));
        assert_eq!(early_cancellation["current"]["days"],json!([today.clone(),green.clone()]));
        let mut green_state = json!({});
        let late: DateTime<Utc> = "2026-12-04T21:59:30Z".parse().unwrap();
        assert!(apply(&mut green_state,"o",vec![today.clone(),green.clone()],json!("04.12.2026 23:58"),SOURCE,late));
        assert_eq!(green_state["current"]["days"],json!([today.clone()]));
        assert!(apply(&mut green_state,"o",vec![today.clone(),green.clone()],json!("04.12.2026 23:59"),SOURCE,late));
        assert_eq!(green_state["current"]["days"],json!([today,green]));
    }

    #[test]
    fn recognizes_community_payload_without_mirror_schema() {
        let payload = json!({"fact":{"data":{"1796335200":{"GPV1.1":{"1":"no"}}}}});
        assert!(feed("zhytomyr","zhytomyr",&payload,SOURCE,now()).is_err());
        let (days,_,source) = feed("zhytomyr","Zhytomyroblenergo",&payload,COMMUNITY_SOURCE,now()).unwrap();
        assert_eq!(days[0]["groups"]["1.1"][0],false);
        assert_eq!(source,COMMUNITY_SOURCE);
        assert!(feed("zhytomyr","Zhytomyroblenergo",&json!({}),COMMUNITY_SOURCE,now()).is_err());
    }
}

#[cfg(test)]
#[tokio::test]
async fn a_proxy_connect_refusal_is_not_an_operator_http_response() {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy = reqwest::Proxy::https(format!("http://{}", listener.local_addr().unwrap())).unwrap();
    let stub = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = [0; 2048];
        let len = stream.read(&mut request).unwrap();
        assert!(request[..len].starts_with(b"CONNECT "));
        stream.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n").unwrap();
    });
    let error = collector_client().proxy(proxy).build().unwrap()
        .get("https://operator.invalid/").send().await.unwrap_err();
    stub.join().unwrap();
    assert!(error.is_connect());
    assert!(error.status().is_none());
}
