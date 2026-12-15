use axum::{
    Json,
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use chrono_tz::Europe::Kyiv;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

#[derive(Default)]
pub struct Query {
    pub region: Option<String>,
    date: Option<String>,
    group: Option<String>,
    format: Option<String>,
    include: Option<String>,
}

impl Query {
    pub fn parse(raw: Option<&str>) -> Result<Self, &'static str> {
        let mut query = Self::default();
        for (key, value) in url::form_urlencoded::parse(raw.unwrap_or("").as_bytes()) {
            let field = match key.as_ref() {
                "region" => &mut query.region,
                "date" => &mut query.date,
                "group" => &mut query.group,
                "format" => &mut query.format,
                "include" => &mut query.include,
                _ => return Err("Use unique region, date, group, format or include parameters"),
            };
            if field.replace(value.into_owned()).is_some() {
                return Err("Use unique region, date, group, format or include parameters");
            }
        }
        Ok(query)
    }
}

pub fn put(headers: &mut HeaderMap, key: HeaderName, value: &str) {
    headers.insert(key, HeaderValue::from_str(value).expect("valid response header"));
}

fn public_headers(headers: &mut HeaderMap) {
    put(headers, header::CONTENT_TYPE, "application/json; charset=utf-8");
    put(headers, header::ACCESS_CONTROL_ALLOW_ORIGIN, "*");
    put(headers, header::ACCESS_CONTROL_EXPOSE_HEADERS, "ETag, Retry-After");
}

fn no_store(status: StatusCode, payload: Value) -> Response {
    let mut response = (status, Json(payload)).into_response();
    public_headers(response.headers_mut());
    put(response.headers_mut(), header::CACHE_CONTROL, "no-store");
    response
}

pub fn failure(status: StatusCode, error: &str) -> Response {
    no_store(status, json!({"error":error}))
}

fn list(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn timestamp(value: &Value) -> Option<DateTime<Utc>> {
    value.as_str()?.parse().ok()
}

fn group_exists(snapshot: &Value, name: &str) -> bool {
    let groups = list(&snapshot["current"]["days"]).iter()
        .filter_map(|value| value["groups"].as_object())
        .flat_map(Map::keys);
    let mut any = false;
    for group in groups {
        any = true;
        if group == name { return true; }
    }
    if any { return false; }
    if snapshot["region"] == "k" {
        return (1..=60).any(|i| name == format!("{i}.1"));
    }
    (1..=6).any(|i| name == format!("{i}.1") || name == format!("{i}.2"))
}

pub fn schedules(snapshot: &Value, query: &Query, incoming: &HeaderMap, now: DateTime<Utc>) -> Response {
    if query.include.as_deref().is_some_and(|value| value != "previous") {
        return failure(StatusCode::BAD_REQUEST, "Invalid include; expected previous");
    }
    let format = query.format.as_deref().unwrap_or("compact");
    if !["compact", "slots"].contains(&format) {
        return failure(StatusCode::BAD_REQUEST, "Invalid format; expected compact or slots");
    }
    let group = query.group.as_deref();
    if group.is_some_and(|name| !group_exists(snapshot, name)) {
        return failure(StatusCode::BAD_REQUEST, "Invalid group for this region");
    }
    let date = query.date.as_deref();
    if date.is_some_and(|date| date.len() != 10 || NaiveDate::parse_from_str(date, "%Y-%m-%d")
        .map_or(true, |parsed| parsed.to_string() != date)) {
        return failure(StatusCode::BAD_REQUEST, "Invalid date; expected YYYY-MM-DD");
    }
    let today = now.with_timezone(&Kyiv).date_naive();
    let date_window = [today.to_string(), (today + TimeDelta::days(1)).to_string()];
    let current = &snapshot["current"];
    let active = list(&current["days"]).iter()
        .filter(|day| day["date"].as_str().is_some_and(|value| date_window.iter().any(|date| date == value)))
        .collect::<Vec<_>>();
    let next_refresh = &snapshot["api"]["nextRefreshAt"];
    if active.is_empty() {
        return no_store(StatusCode::SERVICE_UNAVAILABLE, json!({
            "error":"No saved schedule for today or tomorrow","region":snapshot["region"],
            "source":snapshot["source"],"emergency":crate::emergency::public_notice(&snapshot["emergency"]),"nextRefreshAt":next_refresh,
            "telegramEnabled":snapshot["telegramEnabled"],"telegramUsername":snapshot["telegramUsername"]
        }));
    }
    let days = active.into_iter().filter(|day| date.is_none_or(|date| day["date"] == date)).collect::<Vec<_>>();
    if days.is_empty() {
        return failure(StatusCode::NOT_FOUND, "Schedule for this date has not been published");
    }
    let retained = list(&current["retainedDates"]).iter()
        .filter(|date| days.iter().any(|day| &day["date"] == *date)).collect::<Vec<_>>();
    let interval = snapshot["api"]["refreshIntervalSeconds"].as_i64().unwrap_or(180);
    let stale_after = 300_000.max(interval.saturating_mul(2_500));
    let stale = !snapshot["error"].is_null() && snapshot["error"] != "" ||
        timestamp(&snapshot["lastSuccess"]).is_none_or(|last| (now-last).num_milliseconds() > stale_after);
    let filtered_days = days.iter().map(|day| match group {
        Some(name) => json!({"date":day["date"],"groups":{name:day["groups"].get(name).cloned().unwrap_or_else(|| json!(vec![Value::Null;48]))}}),
        None => (*day).clone(),
    }).collect::<Vec<_>>();
    let mut payload = json!({
        "version":1,"format":format,"region":snapshot["region"],"timeZone":"Europe/Kyiv","generatedAt":current["receivedAt"],
        "checkedAt":snapshot["checkedAt"],"lastSuccess":snapshot["lastSuccess"],"stale":stale,"error":snapshot["error"],
        "refreshIntervalSeconds":interval,"nextRefreshAt":next_refresh,
        "days":format_days(filtered_days, format),"retainedDates":retained,
        "emergency":crate::emergency::public_notice(&snapshot["emergency"]),"source":snapshot["source"],"dataSource":snapshot["dataSource"],
        "telegramEnabled":snapshot["telegramEnabled"],"telegramUsername":snapshot["telegramUsername"]
    });
    if query.include.is_some() {
        let previous = list(&snapshot["previous"]["days"]).iter().filter_map(|day| {
            if retained.contains(&&day["date"]) { return None; }
            let now_day = days.iter().find(|current| current["date"] == day["date"])?;
            let groups = day["groups"].as_object()?.iter().filter(|(name, _)| {
                group.is_none_or(|only| only == name.as_str()) && now_day["groups"].get(*name).is_some()
            }).map(|(name, slots)| (name.clone(), slots.clone())).collect::<Map<_,_>>();
            (!groups.is_empty()).then(|| json!({"date":day["date"],"groups":groups}))
        }).collect();
        payload["previousDays"] = format_days(previous, format);
    }
    let body = payload.to_string();
    let etag = format!("\"{:x}\"", Sha256::digest(body.as_bytes()));
    let matches = incoming.get(header::IF_NONE_MATCH).and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.split(',').any(|candidate| {
            let candidate = candidate.trim();
            candidate == "*" || candidate.strip_prefix("W/").unwrap_or(candidate) == etag
        }));
    let mut response = if matches { StatusCode::NOT_MODIFIED.into_response() } else { body.into_response() };
    let headers = response.headers_mut();
    public_headers(headers);
    let seconds = timestamp(next_refresh).map_or(0, |next| ((next-now).num_milliseconds().max(0)+999)/1000);
    let (browser, shared) = if stale { (0, 10) } else { (seconds.min(30), seconds.min(60)) };
    put(headers, header::ETAG, &etag);
    put(headers, header::RETRY_AFTER, &seconds.to_string());
    put(headers, header::CACHE_CONTROL, &format!("public, max-age={browser}, s-maxage={shared}, must-revalidate"));
    response
}

fn format_days(days: Vec<Value>, format: &str) -> Value {
    if format == "slots" { return Value::Array(days); }
    Value::Array(days.iter().map(compact_day).collect())
}

fn compact_day(day: &Value) -> Value {
    let mut profiles: Vec<([Option<bool>;48], Vec<&str>)> = Vec::new();
    if let Some(groups) = day["groups"].as_object() {
        for (name, values) in groups {
            let slots = std::array::from_fn(|index| values.get(index).and_then(Value::as_bool));
            if let Some((_, names)) = profiles.iter_mut().find(|(known, _)| *known == slots) {
                names.push(name);
            } else {
                profiles.push((slots, vec![name]));
            }
        }
    }
    let schedules = profiles.into_iter().map(|(slots, groups)| {
        let mut profile = json!({"groups":groups,"off":intervals(&slots,Some(false))});
        let unknown = intervals(&slots,None);
        if !unknown.is_empty() { profile["unknown"] = json!(unknown); }
        profile
    }).collect::<Vec<_>>();
    json!({"date":day["date"],"schedules":schedules})
}

fn intervals(slots: &[Option<bool>;48], state: Option<bool>) -> Vec<[String;2]> {
    let clock = |index:usize| format!("{:02}:{:02}",index/2,index%2*30);
    let mut result = Vec::new();
    let mut index = 0;
    while index < slots.len() {
        if slots[index] != state { index += 1; continue; }
        let start = index;
        while index < slots.len() && slots[index] == state { index += 1; }
        result.push([clock(start),clock(index)]);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_identical_profiles_and_marks_missing_slots_unknown() {
        let day = json!({"date":"2026-12-04","groups":{"1.2":[false,true],"1.1":[false,true],"2.1":[true]}});
        let profile = compact_day(&day);
        assert_eq!(profile["schedules"][0],json!({
            "groups":["1.2","1.1"],"off":[["00:00","00:30"]],"unknown":[["01:00","24:00"]]
        }));
        assert_eq!(profile["schedules"][1]["unknown"],json!([["00:30","24:00"]]));
    }

    #[test]
    fn rejects_duplicate_or_unrecognized_parameters() {
        assert!(Query::parse(Some("region=o&region=k")).is_err());
        assert!(Query::parse(Some("region=o&other=123")).is_err());
        assert_eq!(Query::parse(Some("group=1%2E1")).unwrap().group.as_deref(),Some("1.1"));
    }
}
