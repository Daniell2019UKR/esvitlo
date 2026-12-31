use std::{collections::{BTreeSet, HashMap}, env, path::Path, sync::Arc, time::Duration};

use chrono::{DateTime, TimeDelta, Timelike, Utc};
use chrono_tz::Europe::Kyiv;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{App, api, notifications, schedule_image};

type Error = Box<dyn std::error::Error + Send + Sync>;
const EVENT_LABELS: &[(&str, &str)] = &[
    ("publication", "Новий графік"), ("schedule", "Зміна графіка"),
    ("unplanned", "Аварійні відключення"), ("emergency", "Екстрені відключення"),
    ("clearance", "Скасування попередження"), ("reminder", "До відключення"),
    ("restoration", "До відновлення"),
];

pub struct Bot {
    client: reqwest::Client,
    endpoint: String,
    fingerprint: String,
    chats: Option<BTreeSet<i64>>,
}

impl Bot {
    pub async fn from_env() -> Result<Option<Self>, Box<dyn std::error::Error>> {
        let live = env::var_os("ESVITLO_TELEGRAM_TOKEN_FILE");
        let test = env::var_os("ESVITLO_TEST_TELEGRAM_TOKEN_FILE");
        if live.is_some() && test.is_some() { return Err("configure only one Telegram bot".into()); }
        let (file, chats) = if let Some(file) = live {
            if env::var_os("ESVITLO_NOTIFICATION_STATE").is_none() {
                return Err("live Telegram needs a separate notification state directory".into());
            }
            (file, None)
        } else if let Some(file) = test {
            let configured = env::var("ESVITLO_TEST_TELEGRAM_CHAT_IDS")?;
            let chats = configured.split(',').map(|chat| chat.trim().parse::<i64>()).collect::<Result<BTreeSet<_>, _>>()?;
            if chats.is_empty() || chats.contains(&0) { return Err("test Telegram needs a chat allowlist".into()); }
            (file, Some(chats))
        } else { return Ok(None) };
        let raw = tokio::fs::read_to_string(file).await?;
        let token = raw.trim();
        if !token.split_once(':').is_some_and(|(id, key)| !id.is_empty() && id.bytes().all(|c| c.is_ascii_digit())
            && !key.is_empty() && key.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_'))
        {
            return Err("invalid test Telegram token".into());
        }
        let client = reqwest::Client::builder().https_only(true)
            .redirect(reqwest::redirect::Policy::none()).timeout(Duration::from_secs(30)).build()?;
        Ok(Some(Self {
            client, endpoint: format!("https://api.telegram.org/bot{token}"),
            fingerprint: format!("{:x}", Sha256::digest(token.as_bytes())), chats,
        }))
    }

    async fn api(&self, method: &str, payload: Value) -> Result<Value, Error> {
        let response = self.client.post(format!("{}/{method}", self.endpoint))
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(serde_json::to_vec(&payload)?).send().await.map_err(|error| error.without_url())?;
        if !response.status().is_success() { return Err(format!("Telegram HTTP {}", response.status()).into()); }
        let body: Value = serde_json::from_slice(&response.bytes().await.map_err(|error| error.without_url())?)?;
        if body["ok"] != true { return Err("Telegram rejected request".into()); }
        Ok(body.get("result").cloned().unwrap_or_default())
    }

    async fn deliver(&self, event: &Value) -> Result<(&'static str, Option<i64>), Error> {
        let mut payload = event["payload"].clone();
        if event["method"] == "answerCallbackQuery" {
            payload.as_object_mut().ok_or("invalid callback payload")?.remove("chat_id");
            self.api("answerCallbackQuery", payload).await?;
            return Ok(("answerCallbackQuery", None));
        } else if event["method"] == "sendPhoto" {
            let photo = event["photo"].clone();
            let png = tokio::task::spawn_blocking(move || schedule_image::render(&photo)).await?;
            if let Some(png) = png {
                let file = reqwest::multipart::Part::bytes(png).file_name("schedule.png").mime_str("image/png")?;
                let form = reqwest::multipart::Form::new()
                    .text("chat_id", payload["chat_id"].to_string())
                    .text("disable_notification", payload["disable_notification"].to_string())
                    .part("photo", file);
                let form = if let Some(caption) = event["caption"].as_str() {
                    form.text("caption", caption.to_owned())
                } else { form };
                let response = self.client.post(format!("{}/sendPhoto", self.endpoint)).multipart(form)
                    .send().await.map_err(|error| error.without_url())?;
                if response.status().is_success() {
                    // A missing response ID should not retry a photo Telegram already accepted.
                    let message_id = response.bytes().await.ok()
                        .and_then(|body| serde_json::from_slice::<Value>(&body).ok())
                        .and_then(|body| body["result"]["message_id"].as_i64());
                    return Ok(("sendPhoto", message_id));
                }
                // Telegram photo size limits or an unavailable font can degrade to text.
                if response.status() != reqwest::StatusCode::BAD_REQUEST {
                    return Err(format!("Telegram HTTP {}", response.status()).into());
                }
            }
            if let Some(caption) = event["caption"].as_str() {
                let details = payload["text"].as_str().unwrap_or_default();
                payload["text"] = json!(format!("{caption}\n\n{details}").chars().take(4000).collect::<String>());
            }
        }
        let result = self.api("sendMessage", payload).await?;
        Ok(("sendMessage", result["message_id"].as_i64()))
    }

    fn allowed(&self, id: i64) -> bool {
        self.chats.as_ref().is_none_or(|chats| chats.contains(&id))
    }

    pub async fn start(self, app: Arc<App>, dir: &Path) -> Result<(), Error> {
        let path = dir.join(if self.chats.is_some() { "test-telegram.json" } else { "telegram.json" });
        if self.chats.is_none() { tokio::fs::metadata(&path).await?; }
        let state = load(&path, &self.fingerprint).await?;
        tokio::spawn(self.run(app, path, state));
        Ok(())
    }

    async fn run(self, app: Arc<App>, path: std::path::PathBuf, mut state: Value) {
        let mut snapshots = HashMap::new();
        loop {
            match self.tick(&app, &path, &mut state, &mut snapshots).await {
                Ok(()) => {}
                Err(error) => {
                    eprintln!("Telegram tick failed: {error}");
                    tokio::time::sleep(Duration::from_secs(5)).await;
                }
            }
        }
    }

    async fn tick(&self, app: &App, path: &Path, state: &mut Value, snapshots: &mut HashMap<String, Value>) -> Result<(), Error> {
        let username = app.telegram_username.read().await.clone();
        let username = if let Some(user) = username { user } else {
            let me = self.api("getMe", json!({})).await?;
            let username = me["username"].as_str().ok_or("missing Telegram username")?.to_owned();
            *app.telegram_username.write().await = Some(username.clone());
            username
        };
        if let Some(event) = state["queue"].as_array().and_then(|queue| queue.first()).cloned() {
            let mut next = state.clone();
            next["queue"].as_array_mut().unwrap().remove(0);
            if event["schedule_log"]["date"].is_string() && !api::active_date(&event["schedule_log"]["date"], Utc::now()) {
                return commit(path, state, next).await;
            }
            if let Some(chat) = event["payload"]["chat_id"].as_i64().filter(|chat| self.allowed(*chat)) {
                match self.deliver(&event).await {
                    Ok((method, message_id)) if event["schedule_log"].is_object() => {
                        println!("Telegram {}", json!({
                            "event":"delivered","chat_id":chat,"method":method,"message_id":message_id,
                            "schedule":event["schedule_log"]
                        }));
                    }
                    Ok(_) => {}
                    Err(error) => {
                        let message = error.to_string();
                        let drop = message.starts_with("Telegram HTTP 400") || message.starts_with("Telegram HTTP 403");
                        eprintln!("Telegram {}", json!({
                            "event":if drop { "dropped" } else { "retry" },
                            "chat_id":chat,"method":event["method"],"schedule":event["schedule_log"],"error":message
                        }));
                        if !drop { return Err(error); }
                    }
                }
            }
            return commit(path, state, next).await;
        }
        let updates = self.api("getUpdates", json!({
            "offset":state["offset"],"limit":20,"timeout":15,"allowed_updates":["message","callback_query"],
        })).await?;
        let mut next = state.clone();
        for update in updates.as_array().ok_or("invalid Telegram updates")? {
            let Some(id) = update["update_id"].as_i64().filter(|id| *id >= next["offset"].as_i64().unwrap_or(0)) else { continue };
            next["offset"] = json!(id.saturating_add(1));
            let callback = &update["callback_query"];
            let incoming = if callback.is_object() { &callback["message"] } else { &update["message"] };
            let Some(chat) = incoming["chat"]["id"].as_i64().filter(|id| self.allowed(*id)) else { continue };
            let text = if callback.is_object() { &callback["data"] } else { &incoming["text"] };
            let Some(text) = text.as_str().map(str::trim).filter(|text| !text.is_empty() && text.len() <= 1000) else { continue };
            let shared = matches!(incoming["chat"]["type"].as_str(), Some("group" | "supergroup"));
            if !shared && incoming["chat"]["type"] != "private" { continue; }
            let mut sub = next["subscriptions"][chat.to_string()].clone();
            if sub.is_null() { sub = json!({"region":"o","enabled":false,"groups":null,"mode":"sound","view":"cards"}); }
            let Some((verb, _)) = addressed_command(text, &username) else { continue };
            if shared {
                if matches!(verb, "/schedule" | "/start") && !callback.is_object() {
                    let now = Utc::now().timestamp();
                    if sub["lastGroupRequestAt"].as_i64().is_some_and(|at| now.saturating_sub(at) < 30) { continue; }
                    sub["lastGroupRequestAt"] = json!(now);
                    if sub["groups"].is_array() {
                        println!("Telegram {}", json!({
                            "event":"group_schedule_request","chat_id":chat,"update_id":id,
                            "user_id":incoming["from"]["id"],"sender_chat_id":incoming["sender_chat"]["id"],"command":verb
                        }));
                        self.queue_current_schedule(app, &mut next, chat, &sub, id).await;
                    } else {
                        enqueue(&mut next, chat, "Адміністраторе, обери регіон через /region і чергу через /group.".into(), Value::Null, false);
                    }
                    next["subscriptions"][chat.to_string()] = sub;
                    continue;
                }
                let allowed_command = if callback.is_object() {
                    ["region:", "group:", "notify:", "view:", "district:"].iter().any(|prefix| verb.starts_with(prefix))
                } else { matches!(verb, "/region" | "/group" | "/stop" | "/notifications" | "/view" | "/district") };
                if !allowed_command { continue; }
                let actor = if callback.is_object() { &callback["from"] } else { &incoming["from"] };
                let mut allowed = false;
                if actor["is_bot"] != true && (callback.is_object() || incoming["sender_chat"].is_null())
                    && let Some(id) = actor["id"].as_i64()
                    && let Ok(admins) = self.api("getChatAdministrators", json!({"chat_id":chat})).await
                {
                    allowed = admins.as_array().is_some_and(|admins| admins.iter().any(|admin| {
                        admin["user"]["id"] == id && matches!(admin["status"].as_str(), Some("creator" | "administrator"))
                    }));
                }
                if !allowed {
                    let denial = "Налаштування може змінити лише підтверджений адміністратор чату.";
                    if let Some(id) = callback["id"].as_str() {
                        answer(&mut next, chat, id, Some(denial));
                    } else {
                        enqueue(&mut next, chat, denial.into(), Value::Null, false);
                    }
                    continue;
                }
                sub["shared"] = json!(true);
            }
            if let Some(callback_id) = callback["id"].as_str() {
                answer(&mut next, chat, callback_id, None);
            }
            let before = sub.clone();
            let response = command(app, &username, text, &mut sub).await;
            if verb == "/stop" && response.is_some() {
                next["queue"].as_array_mut().unwrap().retain(|event| event["payload"]["chat_id"] != chat);
            }
            if let Some((message, keys)) = response {
                let complete = sub["setup"].is_null() && sub["groups"].is_array();
                let finished_setup = before["setup"] == "notifications" && complete;
                let changed_selection = complete && (before["groups"] != sub["groups"] || before["view"] != sub["view"]);
                if verb != "/schedule" || !complete {
                    enqueue(&mut next, chat, message, keys, false);
                }
                if complete && (matches!(verb, "/schedule" | "/start") || finished_setup || changed_selection) {
                    if shared {
                        let actor = if callback.is_object() { &callback["from"] } else { &incoming["from"] };
                        println!("Telegram {}", json!({
                            "event":"group_schedule_request","chat_id":chat,"update_id":id,
                            "user_id":actor["id"],"sender_chat_id":incoming["sender_chat"]["id"],"command":"settings"
                        }));
                    }
                    self.queue_current_schedule(app, &mut next, chat, &sub, id).await;
                }
            }
            next["subscriptions"][chat.to_string()] = sub;
        }
        let mut new_snapshots = HashMap::new();
        let now = Utc::now();
        let today = now.with_timezone(&Kyiv).date_naive();
        let dates = [today.to_string(), (today + TimeDelta::days(1)).to_string()];
        let subscriptions = next["subscriptions"].clone();
        for (chat, sub) in subscriptions.as_object().into_iter().flatten() {
            let Some(chat) = chat.parse::<i64>().ok().filter(|id| self.allowed(*id)) else { continue };
            if sub["enabled"] != true { continue; }
            let region = sub["region"].as_str().unwrap_or("o");
            if !new_snapshots.contains_key(region) {
                let Ok(snapshot) = app.snapshot(region).await else { continue };
                new_snapshots.insert(region.to_owned(), snapshot);
            }
            let latest = &new_snapshots[region];
            if let Some(previous) = snapshots.get(region) {
                let mut schedule_changes = std::collections::BTreeMap::<(String, &str), Vec<String>>::new();
                for event in notifications::push_events(previous, latest, region, &dates) {
                    let mode = notification_mode(sub, event.kind);
                    if mode == "off" { continue; }
                    if let Some(selected) = sub["noticeDistrict"].as_str() {
                        let key = crate::emergency::district_key(selected);
                        if !event.districts.is_empty() && !event.districts.iter()
                            .any(|district| crate::emergency::district_key(district) == key)
                        {
                            continue;
                        }
                    }
                    let group = event.topic.strip_prefix(&format!("schedule-{region}-"));
                    if group.is_none_or(|group| sub["groups"].as_array().is_some_and(|groups| groups.is_empty() || groups.iter().any(|g| g == group))) {
                        if let Some(date) = &event.date {
                            if let Some(group) = group {
                                schedule_changes.entry((date.clone(), event.kind)).or_default().push(group.to_owned());
                            }
                        } else {
                            enqueue(&mut next, chat, event.body, Value::Null, mode == "silent");
                        }
                    }
                }
                for ((date, kind), changed) in schedule_changes {
                    let old = previous["current"]["days"].as_array().into_iter().flatten().find(|day| day["date"] == date);
                    if let Some(day) = latest["current"]["days"].as_array().into_iter().flatten().find(|day| day["date"] == date) {
                        queue_photo(&mut next, chat, app, sub, latest, day, old, notification_mode(sub, kind) == "silent", Some((kind, &changed)), now);
                    }
                }
            }
            if sub["shared"] == true { continue; }
            let mut places = sub["reminderPlaces"].as_array().cloned().unwrap_or_default();
            places.extend(sub["groups"].as_array().into_iter().flatten().map(|group| json!({
                "id":"primary","name":"Основна","region":region,"group":group,
                "lead":sub["primaryLead"],"restore":sub["primaryRestore"],
            })));
            let seen = &mut next["subscriptions"][chat.to_string()]["remindersSent"];
            if let Some(seen) = seen.as_object_mut() {
                seen.retain(|_, start| start.as_i64().is_some_and(|start| reminder_timestamp(start) + 86400 >= now.timestamp()));
            }
            for place in places {
                let (Some(region), Some(group), Some(id)) = (place["region"].as_str(), place["group"].as_str(), place["id"].as_str()) else { continue };
                if !new_snapshots.contains_key(region) {
                    let Ok(snapshot) = app.snapshot(region).await else { continue };
                    new_snapshots.insert(region.to_owned(), snapshot);
                }
                let name = place["name"].as_str().unwrap_or("Локація");
                for (field, default, kind, restored) in [
                    ("lead", "reminderLead", "reminder", false),
                    ("restore", "restorationLead", "restoration", true),
                ] {
                    let mode = notification_mode(sub, kind);
                    if mode == "off" { continue; }
                    let minutes = if place[field].is_null() { &sub[default] } else { &place[field] };
                    let leads = minutes.as_i64().into_iter().chain(minutes.as_array().into_iter().flatten().filter_map(Value::as_i64));
                    for lead in leads.filter(|lead| (1..=180).contains(lead)) {
                        let Some((start, time)) = due(&new_snapshots[region], group, lead, now, restored) else { continue };
                        let key = format!("{id}|{region}|{group}|{lead}|{restored}|{start}");
                        let seen = &mut next["subscriptions"][chat.to_string()]["remindersSent"];
                        let date = DateTime::from_timestamp(start, 0).unwrap().with_timezone(&Kyiv).date_naive().to_string();
                        let old_key = json!([id,region,group,date,time]).to_string();
                        let old_typed = json!([old_key,kind,lead]).to_string();
                        if !seen[&key].is_null() || !seen[&old_typed].is_null() || kind == "reminder" && !seen[&old_key].is_null() { continue; }
                        seen[&key] = json!(start);
                        let label = if restored { "світло відновлять" } else { "світла не буде" };
                        enqueue(&mut next, chat, format!("⚡ {name} · черга {group}\nЗа графіком {label} з {time}"), Value::Null, mode == "silent");
                    }
                }
            }
        }
        if next != *state { commit(path, state, next).await?; }
        *snapshots = new_snapshots;
        Ok(())
    }

    async fn queue_current_schedule(&self, app: &App, state: &mut Value, chat: i64, sub: &Value, update_id: i64) {
        let start = state["queue"].as_array().unwrap().len();
        let snapshot = app.snapshot(sub["region"].as_str().unwrap_or("o")).await.unwrap_or_default();
        let now = Utc::now();
        let days = api::active_days(&snapshot, now);
        let mut queued = false;
        for day in days {
            let previous = snapshot["previous"]["days"].as_array().into_iter().flatten().find(|candidate| candidate["date"] == day["date"]);
            queued |= queue_photo(state, chat, app, sub, &snapshot, day, previous, false, None, now);
        }
        if !queued {
            enqueue(state, chat, schedule(&snapshot, sub, Utc::now()), Value::Null, false);
            state["queue"].as_array_mut().unwrap().last_mut().unwrap()["schedule_log"] =
                json!({"reason":"request","region":sub["region"].as_str().unwrap_or("o")});
        }
        for event in &mut state["queue"].as_array_mut().unwrap()[start..] {
            event["schedule_log"]["update_id"] = json!(update_id);
        }
    }
}

fn reminder_timestamp(start: i64) -> i64 {
    if start > 10_000_000_000 { start / 1000 } else { start }
}

async fn load(path: &Path, fingerprint: &str) -> Result<Value, Error> {
    match tokio::fs::read(path).await {
        Ok(bytes) => {
            let state: Value = serde_json::from_slice(&bytes)?;
            if state["fingerprint"] != fingerprint { return Err("test Telegram token does not match stored state".into()); }
            if !state["subscriptions"].is_object() || !state["queue"].is_array() || !state["offset"].is_i64() {
                return Err("invalid test Telegram state".into());
            }
            Ok(state)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(json!({
            "fingerprint":fingerprint,"offset":0,"queue":[],"subscriptions":{}
        })),
        Err(error) => Err(error.into()),
    }
}

async fn commit(path: &Path, state: &mut Value, next: Value) -> Result<(), Error> {
    let temp = path.with_extension("tmp");
    tokio::fs::write(&temp, serde_json::to_vec(&next)?).await?;
    tokio::fs::rename(temp, path).await?;
    *state = next;
    Ok(())
}

fn enqueue(state: &mut Value, chat: i64, text: String, keys: Value, silent: bool) {
    let mut payload = json!({"chat_id":chat,"text":text.chars().take(4000).collect::<String>(),"disable_notification":silent});
    if keys.is_object() { payload["reply_markup"] = keys; }
    state["queue"].as_array_mut().unwrap().push(json!({"method":"sendMessage","payload":payload}));
}

fn queue_photo(state: &mut Value, chat: i64, app: &App, sub: &Value, snapshot: &Value, day: &Value, previous: Option<&Value>, silent: bool, update: Option<(&str, &[String])>, now: DateTime<Utc>) -> bool {
    let Some(selected) = sub["groups"].as_array() else { return false };
    if !selected.is_empty() && !selected.iter().any(|group| group.as_str().is_some_and(|group| !day["groups"][group].is_null())) {
        return false;
    }
    let date = day["date"].as_str().unwrap_or_default();
    if !api::active_date(&day["date"], now) { return false; }
    let instant = now.with_timezone(&Kyiv);
    let current_slot = (date == instant.date_naive().to_string()).then(|| instant.hour() * 2 + instant.minute() / 30);
    let day_title = if current_slot.is_some() { "Сьогодні" }
        else if date == (instant.date_naive() + TimeDelta::days(1)).to_string() { "Завтра" }
        else { "Графік" };
    let region = sub["region"].as_str().unwrap_or("o");
    let name = app.catalog["regions"].as_array().into_iter().flatten().find(|entry| entry["code"] == region)
        .and_then(|entry| entry["name"].as_str()).unwrap_or(region);
    let text = schedule(&json!({"current":{"days":[day]},"emergency":snapshot["emergency"]}), sub, now);
    let caption = update.map(|(kind, changed)| schedule_caption(kind, name, date, changed));
    let schedule_log = json!({
        "reason":update.map_or("request", |(kind, _)| kind),"region":region,"date":date,
        "changed_groups":update.map(|(_, groups)| groups)
    });
    if sub["view"] == "text" {
        let text = if let Some(caption) = caption { format!("{caption}\n\n{text}") } else { text };
        enqueue(state, chat, text, Value::Null, silent);
        state["queue"].as_array_mut().unwrap().last_mut().unwrap()["schedule_log"] = schedule_log;
        return true;
    }
    let payload = json!({"chat_id":chat,"text":text.chars().take(4000).collect::<String>(),"disable_notification":silent});
    state["queue"].as_array_mut().unwrap().push(json!({
        "method":"sendPhoto","payload":payload,"caption":caption,"schedule_log":schedule_log,"photo":{
            "day":day,"previousDay":previous,"groups":selected,"view":sub["view"],
            "regionName":name,"emergency":snapshot["emergency"],"currentSlot":current_slot,"dayTitle":day_title
        }
    }));
    true
}

fn schedule_caption(kind: &str, name: &str, date: &str, changed: &[String]) -> String {
    let date = date.split('-').rev().collect::<Vec<_>>().join("-");
    let heading = if kind == "publication" {
        format!("⚡ Додано графік на {date} · {name}")
    } else {
        format!("⚡ Графік оновлено · {name} · {date}\nЗмінилися черги: {}", changed.join(", "))
    };
    let heading: String = heading.chars().take(475).collect();
    format!("{heading}\nhttps://yesvitlo.pp.ua")
}

fn answer(state: &mut Value, chat: i64, id: &str, text: Option<&str>) {
    let mut payload = json!({"chat_id":chat,"callback_query_id":id});
    if let Some(text) = text { payload["text"] = json!(text); }
    state["queue"].as_array_mut().unwrap().push(json!({"method":"answerCallbackQuery","payload":payload}));
}

fn notification_mode<'a>(sub: &'a Value, kind: &str) -> &'a str {
    if kind == "mixed" {
        let modes = [notification_mode(sub, "unplanned"), notification_mode(sub, "emergency")];
        return ["sound", "silent", "off"].into_iter().find(|mode| modes.contains(mode)).unwrap_or("sound");
    }
    sub["notificationModes"][kind].as_str().or_else(|| sub["mode"].as_str()).unwrap_or("sound")
}

fn notification_menu(sub: &Value) -> Value {
    let mut rows = EVENT_LABELS.iter().map(|(kind, label)| {
        let (mode, next) = match notification_mode(sub, kind) {
            "off" => ("Вимкнено", "sound"), "silent" => ("Без звуку", "off"),
            _ => ("Зі звуком", "silent"),
        };
        [json!({"text":format!("{label} · {mode}"),"callback_data":format!("notify:{kind}:{next}")})]
    }).collect::<Vec<_>>();
    let district = sub["noticeDistrict"].as_str().unwrap_or("Усі райони");
    rows.push([json!({"text":format!("Район · {district}"),"callback_data":"district:menu"})]);
    json!({"inline_keyboard":rows})
}

fn menu(buttons: Vec<(&str, String)>, width: usize) -> Value {
    json!({"inline_keyboard":buttons.chunks(width).map(|row| {
        row.iter().map(|(text,callback)| json!({"text":text,"callback_data":callback})).collect::<Vec<_>>()
    }).collect::<Vec<_>>()})
}

fn addressed_command<'a>(text: &'a str, username: &str) -> Option<(&'a str, &'a str)> {
    let (command, arg) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    let (command, target) = command.split_once('@').unwrap_or((command, username));
    target.eq_ignore_ascii_case(username).then_some((command, arg))
}

async fn command(app: &App, username: &str, text: &str, sub: &mut Value) -> Option<(String, Value)> {
    let (command, arg) = addressed_command(text, username)?;
    let region = sub["region"].as_str().unwrap_or("o").to_owned();
    let valid_region = |code: &str| app.catalog["regions"].as_array().is_some_and(|entries| entries.iter().any(|entry| entry["code"] == code));
    let region_menu = || menu(app.catalog["regions"].as_array().into_iter().flatten().filter_map(|entry| {
        Some((entry["name"].as_str()?, format!("region:{}", entry["code"].as_str()?)))
    }).collect(), 1);
    let snapshot = app.snapshot(&region).await.unwrap_or_default();
    let available = groups(&snapshot, &region);
    let group_menu = |region: &str, groups: &[String]| {
        let mut buttons = groups.iter().map(|name| (name.as_str(), format!("group:{region}:{name}"))).collect::<Vec<_>>();
        buttons.push(("Усі групи", format!("group:{region}:all")));
        menu(buttons, if groups.len() > 24 { 4 } else { 2 })
    };
    let view_menu = || menu(vec![("Кольорові картки","view:cards".into()),("Текстові інтервали","view:text".into()),("Погодинна шкала","view:chart".into())], 1);
    let setup_modes = || ("Крок 4 з 4. Як надсилати сповіщення?".into(),
        menu(vec![("Зі звуком","setup:sound".into()),("Без звуку","setup:silent".into()),("Без сповіщень","setup:off".into())], 2));
    let response = if let Some(mode) = command.strip_prefix("setup:") {
        if sub["setup"] != "notifications" || !["sound", "silent", "off"].contains(&mode) { return None; }
        sub.as_object_mut()?.remove("setup");
        sub["enabled"] = json!(mode != "off");
        sub["mode"] = json!(mode);
        sub["notificationModes"] = json!({});
        ("Налаштування збережено.".into(), Value::Null)
    } else if let Some(code) = command.strip_prefix("region:").or((command == "/region" && !arg.is_empty()).then_some(arg.trim())) {
        if !valid_region(code) { ("Невідомий регіон.".into(), region_menu()) } else {
            if code != region {
                sub["region"] = json!(code);
                sub.as_object_mut()?.remove("noticeDistrict");
                sub["groups"] = Value::Null;
                sub["enabled"] = json!(false);
            }
            let setup = !sub["setup"].is_null();
            if setup { sub["setup"] = json!("group"); }
            let snapshot = app.snapshot(code).await.unwrap_or_default();
            let label = app.catalog["regions"].as_array()?.iter().find(|entry| entry["code"] == code)?["name"].as_str().unwrap_or(code);
            (format!("{}{label} · оберіть чергу.", if setup { "Крок 2 з 4. " } else { "" }), group_menu(code, &groups(&snapshot, code)))
        }
    } else if let Some(name) = command.strip_prefix(&format!("group:{region}:"))
        .or((command == "/group" && !arg.is_empty()).then_some(arg.trim()))
    {
        let selected = name.split([' ', ',']).filter(|s| !s.is_empty()).collect::<BTreeSet<_>>();
        if name == "all" || (!selected.is_empty() && selected.iter().all(|n| available.iter().any(|g| g.as_str() == *n))) {
            sub["groups"] = if name == "all" { json!([]) } else { json!(selected) };
            if sub["setup"].is_null() {
                sub["enabled"] = json!(true);
                ("Черги збережено.".into(), Value::Null)
            } else {
                sub["enabled"] = json!(false);
                sub["setup"] = json!("view");
                ("Крок 3 з 4. Оберіть вигляд графіка.".into(), view_menu())
            }
        } else { ("Оберіть доступну чергу.".into(), group_menu(&region, &available)) }
    } else if let Some(view) = command.strip_prefix("view:").or((command == "/view" && !arg.is_empty()).then_some(arg.trim())) {
        let view = match view { "intervals" => "text", "scale" => "chart", view => view };
        if !["cards", "text", "chart"].contains(&view) { return None; }
        if !sub["setup"].is_null() && sub["setup"] != "view" { return None; }
        sub["view"] = json!(view);
        if sub["setup"] == "view" {
            sub["setup"] = json!("notifications");
            setup_modes()
        } else { ("Вигляд збережено.".into(), Value::Null) }
    } else if let Some(district) = command.strip_prefix("district:").filter(|choice| *choice != "menu")
        .or((command == "/district" && !arg.trim().is_empty()).then_some(arg.trim()))
    {
        if district == "all" {
            sub.as_object_mut()?.remove("noticeDistrict");
        } else if district.chars().count() <= 60 && district.chars().all(|c| c.is_alphabetic() || " -’'ʼ".contains(c))
            && district.chars().any(char::is_alphabetic)
        {
            sub["noticeDistrict"] = json!(district);
        } else {
            return Some(("Вкажіть назву району. Наприклад, /district Ізмаїльський.".into(), Value::Null));
        }
        ("Район сповіщень збережено.".into(), notification_menu(sub))
    } else if let Some(mode) = command.strip_prefix("notify:").or((command == "/notifications" && !arg.is_empty()).then_some(arg.trim())) {
        let (kind, mode) = mode.split_once(':').unwrap_or(("", mode));
        if !["sound", "silent", "off"].contains(&mode) { return None; }
        if kind.is_empty() {
            sub["mode"] = json!(mode);
            sub["notificationModes"] = json!({});
        } else {
            if !EVENT_LABELS.iter().any(|(label, _)| *label == kind) { return None; }
            sub["notificationModes"][kind] = json!(mode);
        }
        ("Сповіщення налаштовано.".into(), notification_menu(sub))
    } else {
        match command {
            "/start" if arg.trim() == "setup" => {
                sub["setup"] = json!("region");
                ("Вітаю в єСвітло! Крок 1 з 4. Оберіть регіон.".into(), region_menu())
            }
            "/start" if sub["setup"] == "group" => ("Крок 2 з 4. Оберіть чергу.".into(), group_menu(&region, &available)),
            "/start" if sub["setup"] == "view" => ("Крок 3 з 4. Оберіть вигляд графіка.".into(), view_menu()),
            "/start" if sub["setup"] == "notifications" => setup_modes(),
            "/start" if sub["groups"].is_array() && sub["setup"].is_null() => {
                sub["enabled"] = json!(true);
                if sub["mode"] == "off" { sub["mode"] = json!("sound"); }
                ("Підписку ввімкнено. /schedule — графік.".into(), Value::Null)
            }
            "/start" => {
                sub["setup"] = json!("region");
                ("Вітаю в єСвітло! Крок 1 з 4. Оберіть регіон.".into(), region_menu())
            }
            "/region" => ("Оберіть регіон.".into(), region_menu()),
            "/group" => ("Оберіть чергу.".into(), group_menu(&region, &available)),
            "/stop" => {
                sub.as_object_mut()?.remove("setup");
                sub["enabled"] = json!(false);
                ("Сповіщення вимкнено.".into(), Value::Null)
            }
            "/view" => ("Оберіть вигляд графіка.".into(), view_menu()),
            "/notifications" => ("Сповіщення · натисніть, щоб змінити режим.".into(), notification_menu(sub)),
            "/schedule" if sub["groups"].is_array() => (schedule(&snapshot, sub, Utc::now()), Value::Null),
            "/schedule" => ("Спочатку оберіть чергу.".into(), group_menu(&region, &available)),
            "/district" | "district:menu" => {
                let message = snapshot["emergency"]["message"].as_str().unwrap_or_default();
                let districts = crate::emergency::notice_districts(message);
                let mut buttons = vec![("Усі райони", "district:all".into())];
                buttons.extend(districts.iter().filter(|name| name.len() <= 55)
                    .map(|name| (name.as_str(), format!("district:{name}"))));
                ("Оберіть район для аварійних та екстрених сповіщень. Інший район можна вказати командою /district Назва.".into(), menu(buttons, 1))
            }
            "/reminder" | "/restore" | "/reminder_add" | "/reminder_remove" =>
                (reminder_command(app, sub, command, arg).await, Value::Null),
            _ => ("/region · /group · /schedule · /view · /district · /notifications · /reminder · /restore · /reminder_add · /reminder_remove · /stop".into(), Value::Null),
        }
    };
    Some(response)
}

async fn reminder_command(app: &App, sub: &mut Value, command: &str, arg: &str) -> String {
    if !sub["reminderPlaces"].is_array() { sub["reminderPlaces"] = json!([]); }
    let places = sub["reminderPlaces"].as_array_mut().unwrap();
    if command == "/reminder_add" {
        let fields = arg.split('|').map(str::trim).collect::<Vec<_>>();
        if let [name, region, group] = fields.as_slice()
            && !name.is_empty() && name.encode_utf16().count() <= 40 && places.len() < 12
            && app.catalog["regions"].as_array().is_some_and(|items| items.iter().any(|item| item["code"] == *region))
            && let Ok(snapshot) = app.snapshot(region).await
            && groups(&snapshot, region).iter().any(|g| g.as_str() == *group)
        {
            let nonce = Utc::now().timestamp_micros();
            places.push(json!({"id":nonce.to_string(),"name":name,"region":region,"group":group}));
        } else {
            return "Формат: /reminder_add Назва | код регіону | черга. До 12 локацій.".into();
        }
    } else if command == "/reminder_remove" {
        if let Ok(index) = arg.trim().parse::<usize>()
            && (1..=places.len()).contains(&index)
        {
            places.remove(index - 1);
        }
    } else if !arg.is_empty() {
        let fields = arg.split_whitespace().collect::<Vec<_>>();
        let restored = command == "/restore";
        let index = fields.get(1).map(|text| text.parse::<usize>().ok());
        let usage = format!("{command} 60,15 [номер локації]. 0 — основна локація; off — вимкнути; default — успадкувати.");
        if fields.len() > 2 || index.is_some_and(|i| i.is_none_or(|i| i > places.len())) { return usage; }
        let value = fields[0];
        let minutes = match value {
            "off" | "0" => json!([]),
            "default" if index.is_some() => Value::Null,
            value => {
                let values = value.split(',').map(str::parse::<i64>).collect::<Result<Vec<_>, _>>();
                let Ok(values) = values else { return usage };
                if values.len() > 10 || !values.iter().all(|m| (1..=180).contains(m)) { return usage; }
                json!(values.into_iter().collect::<BTreeSet<_>>())
            }
        };
        match index.flatten() {
            None => sub[if restored { "restorationLead" } else { "reminderLead" }] = minutes,
            Some(0) => sub[if restored { "primaryRestore" } else { "primaryLead" }] = minutes,
            Some(index) => places[index - 1][if restored { "restore" } else { "lead" }] = minutes,
        }
    }
    let mut response = "Нагадування про світло\n0 · Основна локація".to_owned();
    for (index, place) in sub["reminderPlaces"].as_array().into_iter().flatten().enumerate() {
        response.push_str(&format!("\n{} · {} · {} · {}", index + 1, place["name"].as_str().unwrap_or("Локація"),
            place["region"].as_str().unwrap_or(""), place["group"].as_str().unwrap_or("")));
    }
    response.push_str("\n\n/reminder 60,15 · /restore 30 · /reminder_add · /reminder_remove");
    response
}

fn groups(snapshot: &Value, region: &str) -> Vec<String> {
    let mut groups = snapshot["current"]["days"].as_array().into_iter().flatten()
        .flat_map(|day| day["groups"].as_object().into_iter().flat_map(|map| map.keys().cloned()))
        .collect::<BTreeSet<_>>().into_iter().collect::<Vec<_>>();
    if groups.is_empty() {
        return if region == "k" { (1..=60).map(|n| format!("{n}.1")).collect() }
            else { (1..=6).flat_map(|n| [format!("{n}.1"), format!("{n}.2")]).collect() };
    }
    groups.sort_by_key(|group| group.split_once('.').and_then(|(a, b)| Some((a.parse::<u32>().ok()?, b.parse::<u32>().ok()?))));
    groups
}

fn schedule(snapshot: &Value, sub: &Value, now: DateTime<Utc>) -> String {
    let mut result = String::new();
    if snapshot["emergency"]["active"] == true {
        result.push_str(snapshot["emergency"]["message"].as_str().unwrap_or("Діє попередження оператора."));
        result.push('\n');
    }
    let selected = sub["groups"].as_array().into_iter().flatten().collect::<Vec<_>>();
    let mut has_days = false;
    for day in api::active_days(snapshot, now) {
        has_days = true;
        result.push_str(&format!("\n{}\n", day["date"].as_str().unwrap_or("")));
        for (name, slots) in day["groups"].as_object().into_iter().flatten() {
            if !selected.is_empty() && !selected.iter().any(|g| g.as_str() == Some(name.as_str())) { continue; }
            let Some(slots) = slots.as_array() else { continue };
            let mut intervals = Vec::new();
            let mut start = 0;
            while start < slots.len() {
                let mut end = start + 1;
                while slots.get(end) == Some(&slots[start]) { end += 1; }
                if slots[start] != true {
                    intervals.push(format!("{}–{}{}", time(start), time(end), if slots[start].is_null() { " ?" } else { "" }));
                }
                start = end;
            }
            let line = if intervals.is_empty() { "Відключень за графіком немає".into() } else { intervals.join(", ") };
            result.push_str(&format!("{name}: {line}\n"));
        }
    }
    if !has_days {
        let message = if api::unpublished_today(snapshot, now) {
            "ДТЕК ще не опублікував графік на сьогодні."
        } else {
            snapshot["error"].as_str().filter(|error| !error.is_empty())
                .unwrap_or("Графік на сьогодні та завтра наразі недоступний.")
        };
        result.push_str(message);
    }
    result
}

fn time(slot: usize) -> String { format!("{:02}:{:02}", slot / 2, (slot % 2) * 30) }

fn due(snapshot: &Value, group: &str, lead: i64, now: DateTime<Utc>, restored: bool) -> Option<(i64, String)> {
    if !snapshot["error"].is_null() || snapshot["emergency"]["active"] == true { return None; }
    let start = (now.timestamp() + lead * 60).div_euclid(1800) * 1800;
    if start <= now.timestamp() || now.timestamp() - (start - lead * 60) >= 60 { return None; }
    let at = DateTime::from_timestamp(start, 0)?.with_timezone(&Kyiv);
    let slot = (at.hour() * 2 + at.minute() / 30) as usize;
    let day_slots = |date: String| {
        if snapshot["current"]["retainedDates"].as_array().is_some_and(|dates| dates.iter().any(|d| d == &date)) {
            return None;
        }
        snapshot["current"]["days"].as_array()?.iter().find(|day| day["date"] == date)?["groups"][group].as_array()
    };
    let slots = day_slots(at.date_naive().to_string())?;
    let previous = if slot > 0 { slots.get(slot - 1) }
        else { day_slots((at - TimeDelta::minutes(1)).date_naive().to_string()).and_then(|day| day.get(47)) };
    let transition = if restored { previous == Some(&Value::Bool(false)) }
        else { previous == Some(&Value::Bool(true)) || slot == 0 && previous.is_none() };
    (transition && slots.get(slot).and_then(Value::as_bool) == Some(restored)).then(|| (start, time(slot)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_schedule_commands_respect_the_bot_mention() {
        for verb in ["/start", "/schedule"] {
            assert_eq!(addressed_command(&format!("{verb}@OtherBot"), "TestBot"), None);
            assert_eq!(addressed_command(&format!("{verb}@"), "TestBot"), None);
            assert_eq!(addressed_command(&format!("{verb}@testbot arg"), "TestBot"), Some((verb, "arg")));
            assert_eq!(addressed_command(verb, "TestBot"), Some((verb, "")));
        }
    }

    #[test]
    fn automatic_captions_have_date_groups_and_site() {
        assert_eq!(schedule_caption("publication", "Одеса та область", "2026-12-06", &[]),
            "⚡ Додано графік на 06-12-2026 · Одеса та область\nhttps://yesvitlo.pp.ua");
        assert_eq!(schedule_caption("schedule", "Одеса та область", "2026-12-06", &["4.2".into(), "5.1".into()]),
            "⚡ Графік оновлено · Одеса та область · 06-12-2026\nЗмінилися черги: 4.2, 5.1\nhttps://yesvitlo.pp.ua");
    }

    #[test]
    fn distinguishes_unpublished_schedules_from_source_errors() {
        let now = "2026-12-31T12:00:00Z".parse().unwrap();
        let mut snapshot = json!({"unpublishedDate":"2026-12-31","checkedAt":"2026-12-31T11:59:00Z"});
        assert_eq!(schedule(&snapshot, &Value::Null, now), "ДТЕК ще не опублікував графік на сьогодні.");
        snapshot["error"] = json!("Джерело тимчасово недоступне.");
        assert_eq!(schedule(&snapshot, &Value::Null, now), "Джерело тимчасово недоступне.");
    }

    #[test]
    fn schedules_preserve_unknown_slots_and_skip_reminders_during_emergency() {
        let mut snapshot = json!({"current":{"days":[{"date":"2026-12-05","groups":{"1.1":[true,false,null],"2.1":[true,true,true]}}]}});
        let sub = json!({"groups":["1.1"],"view":"intervals"});
        let now = "2026-12-04T22:25:00Z".parse().unwrap();
        let text = schedule(&snapshot, &sub, now);
        assert!(text.contains("00:30–01:00, 01:00–01:30 ?"));
        assert!(!text.contains("2.1"));
        let mut chart = sub.clone();
        chart["view"] = json!("chart");
        assert_eq!(schedule(&snapshot, &chart, now), text);
        assert_eq!(due(&snapshot, "1.1", 5, now, false).unwrap().1, "00:30");
        snapshot["emergency"]["active"] = json!(true);
        assert_eq!(due(&snapshot, "1.1", 5, now, false), None);
    }

    #[test]
    fn schedule_excludes_yesterday_after_kyiv_midnight() {
        let now = "2026-12-25T22:01:00Z".parse().unwrap();
        let yesterday = json!({"date":"2026-12-25","groups":{"1.1":[false]}});
        let tomorrow = json!({"date":"2026-12-27","groups":{"1.1":[false]}});
        let sub = json!({"groups":["1.1"]});
        let snapshot = json!({"current":{"days":[yesterday]}});
        assert_eq!(schedule(&snapshot, &sub, now), "Графік на сьогодні та завтра наразі недоступний.");
        let snapshot = json!({"current":{"days":[yesterday,tomorrow]}});
        let text = schedule(&snapshot, &sub, now);
        assert!(!text.contains("2026-12-25"));
        assert!(text.contains("2026-12-27"));
    }

    #[tokio::test]
    async fn configures_queues_and_notification_modes_for_test_chat() {
        let app = App {
            catalog: serde_json::from_str(include_str!("../regions.json")).unwrap(),
            data: std::path::PathBuf::from("fixtures"),
            now: None, cek: None, operators: None,
            address_requests: tokio::sync::Semaphore::new(3),
            telegram_username: tokio::sync::RwLock::new(None),
            snapshots: None,
            web: None,
        };
        let mut state = json!({"queue":[]});
        let day = json!({"date":"2026-12-06","groups":{"2.1":[true,false]}});
        let now = "2026-12-06T10:00:00Z".parse().unwrap();
        for view in ["cards", "text"] {
            let selection = json!({"groups":["2.1"],"region":"o","view":view});
            assert!(queue_photo(&mut state, -100, &app, &selection, &Value::Null, &day, None, false,
                Some(("schedule", &["2.1".into()])), now));
            let tomorrow = now + TimeDelta::days(1);
            assert!(!queue_photo(&mut state, -100, &app, &selection, &Value::Null, &day, None, false, None, tomorrow));
            assert_eq!(state["queue"].as_array().unwrap().last().unwrap()["schedule_log"],
                json!({"reason":"schedule","region":"o","date":"2026-12-06","changed_groups":["2.1"]}));
        }
        let mut sub = json!({"groups":null,"region":"o"});
        assert!(command(&app, "TestBot", "/group@OtherBot 2.1", &mut sub).await.is_none());
        command(&app, "TestBot", "/group@TestBot 2.1", &mut sub).await.unwrap();
        assert_eq!(sub["groups"], json!(["2.1"]));
        command(&app, "TestBot", "notify:emergency:off", &mut sub).await.unwrap();
        command(&app, "TestBot", "notify:unplanned:silent", &mut sub).await.unwrap();
        assert_eq!(notification_mode(&sub, "mixed"), "silent");
        command(&app, "TestBot", "/reminder_add Робота | o | 2.1", &mut sub).await.unwrap();
        command(&app, "TestBot", "/reminder 60,15 1", &mut sub).await.unwrap();
        assert_eq!(sub["reminderPlaces"][0]["lead"], json!([15,60]));
        command(&app, "TestBot", "/reminder_remove 1", &mut sub).await.unwrap();
        assert_eq!(sub["reminderPlaces"], json!([]));
        command(&app, "TestBot", "/stop", &mut sub).await.unwrap();
        assert_eq!(sub["enabled"], false);
        let mut fresh = json!({"region":"o","groups":null,"enabled":false});
        for (input, step) in [
            ("/start", 1), ("region:o", 2), ("group:o:2.1", 3), ("/start", 3), ("view:cards", 4),
        ] {
            let (response, keyboard) = command(&app, "TestBot", input, &mut fresh).await.unwrap();
            assert!(response.contains(&format!("Крок {step} з 4")));
            assert!(keyboard["inline_keyboard"].is_array());
            assert_eq!(fresh["enabled"], false);
        }
        assert_eq!(fresh["view"], "cards");
        command(&app, "TestBot", "setup:off", &mut fresh).await.unwrap();
        assert!(fresh["setup"].is_null());
        assert_eq!(fresh["enabled"], false);
        let (response, _) = command(&app, "TestBot", "/start setup", &mut fresh).await.unwrap();
        assert!(response.contains("Крок 1 з 4"));
    }
}
