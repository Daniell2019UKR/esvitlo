mod address;
mod api;
mod collector;
mod emergency;
mod notifications;
mod schedule_image;
mod telegram;

use std::{collections::HashMap, env, net::{IpAddr, SocketAddr}, path::{Path, PathBuf}, sync::Arc, time::Duration};
use axum::{
    Router,
    extract::{ConnectInfo, DefaultBodyLimit, RawQuery, Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json,
};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use tokio::{sync::Mutex, time::Instant};
use tower_http::{services::{ServeDir, ServeFile}, set_header::SetResponseHeaderLayer};

const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; connect-src 'self'; manifest-src 'self'; worker-src 'self'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'";
const SNAPSHOT_IDLE: Duration = Duration::from_secs(120);
type SnapshotCache = Arc<Mutex<HashMap<String, (Instant, Value)>>>;

struct App {
    catalog: Value,
    data: PathBuf,
    now: Option<DateTime<Utc>>,
    cek: Option<address::Cek>,
    operators: Option<address::Operators>,
    address_requests: Semaphore,
    telegram_username: tokio::sync::RwLock<Option<String>>,
    snapshots: Option<SnapshotCache>,
    web: Option<PublicWeb>,
}

struct PublicWeb {
    bot: String,
    trusted_proxy: Option<IpAddr>,
    schedule_limit: Mutex<RequestWindow>,
    address_limit: Mutex<RequestWindow>,
}

#[derive(Default)]
struct RequestWindow {
    minute: i64,
    requests: usize,
    clients: HashMap<IpAddr, usize>,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let catalog = serde_json::from_str(include_str!("../regions.json"))?;
    let data = env::var_os("ESVITLO_SNAPSHOTS").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("fixtures"));
    let now = env::var("ESVITLO_TEST_NOW").ok().map(|value| value.parse()).transpose()?;
    let collect = env::var("ESVITLO_COLLECT_MIRROR").as_deref() == Ok("1");
    let snapshots: Option<SnapshotCache> = (collect || now.is_some()).then(Default::default);
    let live_firebase = match (env::var("ESVITLO_FCM_PROJECT_ID").ok(), env::var_os("ESVITLO_FCM_CREDENTIALS_FILE")) {
        (Some(project), Some(file)) => Some(Arc::new(notifications::Firebase::service_account(&project, Path::new(&file))
            .map_err(std::io::Error::other)?)),
        (None, None) => None,
        _ => return Err("Firebase needs both a project ID and a service account file".into()),
    };
    if env::var("ESVITLO_FCM_VALIDATE_ONLY").as_deref() == Ok("1") {
        live_firebase.as_ref().ok_or("missing Firebase credentials")?.validate().await.map_err(std::io::Error::other)?;
        println!("FCM accepted validation without delivery");
        return Ok(());
    }
    let notification_state = env::var_os("ESVITLO_NOTIFICATION_STATE").map(PathBuf::from);
    if live_firebase.is_some() && (collect || notification_state.is_none()) {
        return Err("live Firebase needs a separate notification state directory and external snapshots".into());
    }
    if collect {
        if now.is_some() { return Err("ESVITLO_TEST_NOW cannot be used with live collection".into()); }
        tokio::fs::create_dir_all(&data).await?;
        let official = env::var("ESVITLO_COLLECT_DTEK").as_deref() == Ok("1");
        let notification_preview = env::var("ESVITLO_PREVIEW_NOTIFICATIONS").as_deref() == Ok("1");
        let firebase = match (env::var("ESVITLO_TEST_FCM_PROJECT_ID").ok(), env::var_os("ESVITLO_TEST_FCM_ACCESS_TOKEN_FILE")) {
            (Some(project), Some(file)) => Some(Arc::new(notifications::Firebase::new(&project, file.into())?)),
            (None, None) => None,
            _ => return Err("test Firebase needs both a project ID and an access-token file".into()),
        };
        if let Some(firebase) = firebase.clone() {
            let data = data.clone();
            tokio::spawn(async move { firebase.watch_releases(&data).await; });
        }
        let collector = collector::Collector::new(data.clone(), official, notification_preview, firebase, snapshots.clone().unwrap())?;
        tokio::spawn(collector.run());
    }
    let bind = env::var("ESVITLO_BIND").unwrap_or_else(|_| "127.0.0.1:3000".into());
    let listener = tokio::net::TcpListener::bind(&bind).await?;
    let cek = (env::var("ESVITLO_ENABLE_CEK").as_deref() == Ok("1"))
        .then(address::Cek::new).transpose()?;
    let operators = (env::var("ESVITLO_ENABLE_OPERATOR_ADDRESSES").as_deref() == Ok("1"))
        .then(address::Operators::new).transpose()?;
    let web = env::var("ESVITLO_PUBLIC_BOT_USERNAME").ok().filter(|bot| !bot.is_empty()).map(|bot| {
        if !(5..=32).contains(&bot.len()) || !bot.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return Err("invalid public Telegram username");
        }
        let proxy = env::var("ESVITLO_TRUSTED_PROXY_IP").unwrap_or_default();
        let trusted_proxy = (!proxy.trim().is_empty()).then(|| proxy.trim().parse::<IpAddr>())
            .transpose().map_err(|_| "invalid ESVITLO_TRUSTED_PROXY_IP")?;
        Ok(PublicWeb { bot, trusted_proxy, schedule_limit: Mutex::default(), address_limit: Mutex::default() })
    }).transpose()?;
    let state = Arc::new(App {
        catalog, data, now, cek, operators, address_requests: Semaphore::new(3),
        telegram_username: tokio::sync::RwLock::new(None),
        snapshots, web,
    });
    if let Some(bot) = telegram::Bot::from_env().await? {
        let dir = notification_state.as_ref().unwrap_or(&state.data);
        tokio::fs::create_dir_all(dir).await?;
        bot.start(state.clone(), dir).await.map_err(std::io::Error::other)?;
    }
    if let Some(firebase) = live_firebase {
        let state_dir = notification_state.unwrap();
        tokio::fs::create_dir_all(&state_dir).await?;
        let app = state.clone();
        let release = firebase.clone();
        tokio::spawn(async move { release.watch_releases(&state_dir).await; });
        tokio::spawn(async move { firebase.watch_snapshots(&app).await; });
    }
    let maintenance = state.clone();
    tokio::spawn(async move {
        let mut timer = tokio::time::interval(Duration::from_secs(30));
        loop {
            timer.tick().await;
            if let Some(cache) = &maintenance.snapshots {
                cache.lock().await.retain(|_, (used, _)| used.elapsed() < SNAPSHOT_IDLE);
            }
            if let Some(cek) = &maintenance.cek { cek.evict_expired(); }
            if let Some(operators) = &maintenance.operators { operators.evict_expired(); }
        }
    });
    let app = router(state, Path::new("public"));
    println!("єСвітло Rust preview on {}", listener.local_addr()?);
    axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await?;
    Ok(())
}

fn router(state: Arc<App>, public: &Path) -> Router {
    let concept = ServeFile::new(public.join("concept.html"));
    let router = Router::new()
        .route_service("/", concept.clone())
        .route_service("/concept", concept.clone())
        .route_service("/concept-dark", concept)
        .route_service("/compact", ServeFile::new(public.join("index.html")))
        .route("/health", get(|| async { "ok" }))
        .route("/api/v1/regions", get(regions).options(read_preflight))
        .route("/api/v1/schedules", get(schedules).options(read_preflight))
        .route("/api/schedule", get(legacy_schedule))
        .route("/api/v1/address-queue", post(address_preview).options(address_preflight)
            .layer(DefaultBodyLimit::max(2048)))
        .route("/api/v1/address-outage", axum::routing::any(gone))
        .route("/api/v1/address-watch", axum::routing::any(gone))
        .fallback_service(ServeDir::new(public))
        .layer(SetResponseHeaderLayer::if_not_present(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff")))
        .layer(SetResponseHeaderLayer::if_not_present(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(CSP)))
        .layer(SetResponseHeaderLayer::if_not_present(header::REFERRER_POLICY, HeaderValue::from_static("strict-origin-when-cross-origin")))
        .with_state(state.clone());
    if state.web.is_some() {
        router.layer(middleware::from_fn_with_state(state, public_web))
    } else {
        router.layer(SetResponseHeaderLayer::if_not_present(HeaderName::from_static("x-robots-tag"), HeaderValue::from_static("noindex, nofollow")))
    }
}

fn client_ip(request: &Request, trusted_proxy: Option<IpAddr>) -> Option<IpAddr> {
    let peer = request.extensions().get::<ConnectInfo<SocketAddr>>()?.0.ip().to_canonical();
    if trusted_proxy.map(|ip| ip.to_canonical()) == Some(peer) {
        let mut forwarded = request.headers().get_all("x-dtek-client-ip").iter();
        if let (Some(value), None) = (forwarded.next(), forwarded.next())
            && let Some(ip) = value.to_str().ok().and_then(|value| value.parse::<IpAddr>().ok())
        {
            return Some(ip.to_canonical());
        }
    }
    Some(peer)
}

async fn public_web(State(app): State<Arc<App>>, request: Request, next: Next) -> Response {
    let web = app.web.as_ref().unwrap();
    let path = request.uri().path();
    if request.uri().path_and_query().is_some_and(|value| value.as_str().len() > 2048) {
        return StatusCode::URI_TOO_LONG.into_response();
    }
    let no_cache = matches!(path, "/" | "/concept" | "/concept-dark" | "/compact" | "/privacy.html" | "/sw.js" | "/concept.html" | "/index.html");
    let address = path == "/api/v1/address-queue";
    let versioned = matches!(path, "/api/v1/regions" | "/api/v1/schedules");
    let clock = Utc::now().timestamp();
    if address && request.method() == Method::POST || versioned || path == "/api/schedule" {
        if let Some(client) = client_ip(&request, web.trusted_proxy) {
            let (limit, per_client, total) = if address { (&web.address_limit, 10, 60) }
                else { (&web.schedule_limit, 120, 2400) };
            let mut window = limit.lock().await;
            let minute = clock.div_euclid(60);
            if window.minute != minute { *window = RequestWindow { minute, ..Default::default() }; }
            if window.requests >= total || window.clients.get(&client).copied().unwrap_or(0) >= per_client {
                let mut response = if address {
                    (StatusCode::TOO_MANY_REQUESTS, Json(json!({"status":"rate_limited","groups":[]}))).into_response()
                } else { StatusCode::TOO_MANY_REQUESTS.into_response() };
                let headers = response.headers_mut();
                api::put(headers, header::RETRY_AFTER, &(60 - clock.rem_euclid(60)).to_string());
                api::put(headers, header::CACHE_CONTROL, "no-store");
                if versioned || address {
                    api::put(headers, header::ACCESS_CONTROL_ALLOW_ORIGIN, "*");
                    api::put(headers, header::ACCESS_CONTROL_EXPOSE_HEADERS, "Retry-After");
                }
                return response;
            }
            *window.clients.entry(client).or_default() += 1;
            window.requests += 1;
        }
    }
    let mut response = next.run(request).await;
    if no_cache { api::put(response.headers_mut(), header::CACHE_CONTROL, "no-cache"); }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_ip_requires_a_trusted_peer_and_one_valid_header() {
        let peer: SocketAddr = "172.30.0.2:34567".parse().unwrap();
        let trusted = Some(peer.ip());
        let direct = Some("172.30.0.3".parse().unwrap());
        let client = Some("192.0.2.5".parse().unwrap());
        let mut request = Request::new(axum::body::Body::empty());
        request.headers_mut().insert("x-dtek-client-ip", HeaderValue::from_static("::ffff:192.0.2.5"));
        assert_eq!(client_ip(&request, trusted), None);
        request.extensions_mut().insert(ConnectInfo(peer));
        assert_eq!(client_ip(&request, None), trusted);
        assert_eq!(client_ip(&request, direct), trusted);
        assert_eq!(client_ip(&request, trusted), client);
        request.headers_mut().append("x-dtek-client-ip", HeaderValue::from_static("192.0.2.6"));
        assert_eq!(client_ip(&request, trusted), trusted);
        request.headers_mut().insert("x-dtek-client-ip", HeaderValue::from_static("invalid"));
        assert_eq!(client_ip(&request, trusted), trusted);
    }
}

async fn regions(State(app): State<Arc<App>>) -> Response {
    let mut response = Json(app.catalog.clone()).into_response();
    api::put(response.headers_mut(), header::ACCESS_CONTROL_ALLOW_ORIGIN, "*");
    api::put(response.headers_mut(), header::CACHE_CONTROL, "public, max-age=300");
    response
}

async fn schedules(State(app): State<Arc<App>>, RawQuery(raw): RawQuery, headers: HeaderMap) -> Response {
    let (region, query) = match app.selection(raw.as_deref()) {
        Ok(value) => value,
        Err(error) => return api::failure(StatusCode::BAD_REQUEST, error),
    };
    let snapshot = match app.snapshot(region).await {
        Ok(value) => value,
        Err(error) => {
            eprintln!("snapshot {region}: {error}");
            return api::failure(StatusCode::SERVICE_UNAVAILABLE, "Schedule snapshot unavailable");
        }
    };
    api::schedules(&snapshot, &query, &headers, app.now.unwrap_or_else(Utc::now))
}

async fn legacy_schedule(State(app): State<Arc<App>>, RawQuery(raw): RawQuery) -> Response {
    let Ok((region, _)) = app.selection(raw.as_deref()) else {
        return api::failure(StatusCode::BAD_REQUEST, "Invalid region; see /api/v1/regions");
    };
    match app.snapshot(region).await {
        Ok(mut snapshot) => {
            if let Some(fields) = snapshot.as_object_mut() {
                fields.remove("emergencySeen");
                fields.remove("emergencyRepeated");
            }
            let mut response = Json(snapshot).into_response();
            api::put(response.headers_mut(), header::CACHE_CONTROL, "no-store");
            response
        }
        Err(_) => api::failure(StatusCode::SERVICE_UNAVAILABLE, "Schedule snapshot unavailable"),
    }
}

impl App {
    fn selection(&self, raw: Option<&str>) -> Result<(&str, api::Query), &'static str> {
        let query = api::Query::parse(raw)?;
        let region = query.region.as_deref().unwrap_or("o");
        let code = self.catalog["regions"].as_array().and_then(|regions| {
            regions.iter().find_map(|value| value["code"].as_str().filter(|code| *code == region))
        }).ok_or("Invalid region; see /api/v1/regions")?;
        Ok((code, query))
    }

    async fn snapshot(&self, region: &str) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        let read = async {
            let snapshot = match tokio::fs::read(self.data.join(format!("state-{region}.json"))).await {
                Ok(bytes) => serde_json::from_slice::<Value>(&bytes)?,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => json!({}),
                Err(error) => return Err(error.into()),
            };
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>(snapshot)
        };
        let mut snapshot = if let Some(cache) = &self.snapshots {
            let mut cache = cache.lock().await;
            if let Some((used, snapshot)) = cache.get_mut(region) {
                *used = Instant::now();
                snapshot.clone()
            } else {
                let snapshot = read.await?;
                cache.insert(region.to_owned(), (Instant::now(), snapshot.clone()));
                snapshot
            }
        } else {
            read.await?
        };
        let fields = snapshot.as_object_mut().ok_or("snapshot must be a JSON object")?;
        fields.remove("mirrorVersions");
        fields.remove("mirrorPending");
        fields.remove("emergencyCandidate");
        if fields.get("region").and_then(Value::as_str).is_some_and(|code| code != region) ||
            fields.get("current").and_then(|value| value["region"].as_str()).is_some_and(|code| code != region) {
            return Err("snapshot belongs to a different region".into());
        }
        let source = self.catalog["regions"].as_array().unwrap().iter()
            .find(|value| value["code"] == region).map(|value| value["source"].clone()).unwrap_or(Value::Null);
        fields.insert("region".into(), json!(region));
        fields.insert("source".into(), source.clone());
        let data_source = fields.get("current").and_then(|current| current.get("dataSource"))
            .filter(|value| !value.is_null()).cloned().unwrap_or(source);
        fields.insert("dataSource".into(), data_source);
        let username = self.telegram_username.read().await;
        let username = self.web.as_ref().map(|web| web.bot.as_str()).or(username.as_deref());
        fields.insert("telegramEnabled".into(), json!(username.is_some()));
        fields.insert("telegramUsername".into(), json!(username));
        for key in ["current","previous","checkedAt","lastSuccess","error"] {
            fields.entry(key).or_insert(Value::Null);
        }
        fields.entry("emergency").or_insert_with(|| json!({"active":null,"message":null,"areas":[],"checkedAt":null,"stale":true}));
        if !fields.contains_key("api") {
            let interval = if self.web.is_some() && matches!(region, "o" | "k" | "kr" | "dn" | "d") { 60 } else { 180 };
            let next = fields["checkedAt"].as_str().and_then(|value| value.parse::<DateTime<Utc>>().ok())
                .map(|checked| (checked + chrono::TimeDelta::seconds(interval)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
            fields.insert("api".into(), json!({"endpoint":"/api/v1/schedules","refreshIntervalSeconds":interval,"nextRefreshAt":next}));
        }
        Ok(snapshot)
    }

    async fn lookup_groups(&self, region: &str, input: &Value) -> Option<Vec<String>> {
        match region {
            "cek" => self.cek.as_ref()?.resolve(input).await,
            "o" | "mykolaiv" => self.operators.as_ref()?.resolve(region, input).await,
            _ => None,
        }
    }
}

async fn address_preview(State(app): State<Arc<App>>, Json(input): Json<Value>) -> Response {
    let valid_region = app.catalog["regions"].as_array().is_some_and(|regions| {
        regions.iter().any(|region| region["code"] == input["region"])
    });
    let valid_fields = input.as_object().is_some_and(|fields| fields.len() == 4)
        && ["region", "city", "street", "house"].iter().all(|key| {
            input[*key].as_str().is_some_and(|value| {
                value.chars().any(|c| !address::is_js_whitespace(c))
                    && value.encode_utf16().count() <= 100
                    && !value.chars().any(|c| c.is_ascii_control())
            })
        });
    let region = input["region"].as_str().unwrap_or_default();
    let source = match region {
        "cek" => Some(address::CEK_SOURCE),
        "o" => Some(address::ODESA_SOURCE),
        "mykolaiv" => Some(address::MYKOLAIV_SOURCE),
        _ => None,
    };
    let (status, body, retry) = if !valid_region || !valid_fields {
        (StatusCode::BAD_REQUEST, json!({"status":"invalid","groups":[]}), false)
    } else if let Some(source) = source {
        if let Ok(_permit) = app.address_requests.try_acquire() {
            let groups = app.lookup_groups(region, &input).await;
            let outcome = match &groups {
                Some(groups) if groups.is_empty() => "not_found",
                Some(_) => "ok",
                None => "unavailable",
            };
            (StatusCode::OK, json!({
                "status": outcome, "groups": groups.unwrap_or_default(), "source": source,
            }), false)
        } else {
            (StatusCode::TOO_MANY_REQUESTS, json!({"status":"rate_limited","groups":[]}), true)
        }
    } else {
        (StatusCode::OK, json!({"status":"unsupported","groups":[]}), false)
    };
    let mut response = (status, Json(body)).into_response();
    api::put(response.headers_mut(), header::ACCESS_CONTROL_ALLOW_ORIGIN, "*");
    api::put(response.headers_mut(), header::ACCESS_CONTROL_EXPOSE_HEADERS, "Retry-After");
    api::put(response.headers_mut(), header::CACHE_CONTROL, "private, no-store");
    if retry {
        api::put(response.headers_mut(), header::RETRY_AFTER, "5");
    }
    response
}

async fn read_preflight() -> Response {
    preflight("GET, HEAD, OPTIONS", "If-None-Match")
}

async fn address_preflight() -> Response {
    preflight("POST, OPTIONS", "Content-Type")
}

fn preflight(methods: &str, headers: &str) -> Response {
    let mut response = StatusCode::NO_CONTENT.into_response();
    api::put(response.headers_mut(), header::ACCESS_CONTROL_ALLOW_ORIGIN, "*");
    api::put(response.headers_mut(), header::ACCESS_CONTROL_ALLOW_METHODS, methods);
    api::put(response.headers_mut(), header::ACCESS_CONTROL_ALLOW_HEADERS, headers);
    response
}

async fn gone() -> Response {
    (StatusCode::GONE, [(header::CACHE_CONTROL, "no-store")]).into_response()
}
