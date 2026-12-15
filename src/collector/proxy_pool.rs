use std::{collections::{HashMap, HashSet, VecDeque}, env, net::{IpAddr, SocketAddr}};

use super::{Collector, Duration, Instant, PROXY_RETRY, collector_client};
use tokio::sync::Mutex;

const EU: &str = "AT BE BG HR CY CZ DK EE FI FR DE GR HU IE IT LV LT LU MT NL PL PT RO SK SI ES SE";
const MAX_ATTEMPTS: usize = 2;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) struct Route {
    address: SocketAddr,
    scheme: &'static str,
}

impl Route {
    fn proxy(self) -> Result<reqwest::Proxy, reqwest::Error> {
        reqwest::Proxy::https(format!("{}://{}", self.scheme, self.address))
    }
}

pub struct Pool {
    endpoint: reqwest::Url,
    key: reqwest::header::HeaderValue,
    client: reqwest::Client,
    countries: HashSet<String>,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    refresh_at: Option<Instant>,
    routes: Vec<Route>,
    next: usize,
    blocked: HashMap<Route, Instant>,
}

impl Pool {
    pub fn from_env() -> Result<Option<Self>, Box<dyn std::error::Error>> {
        let Some(url) = env::var("DTEK_PROXY_GATEWAY_URL").ok().filter(|url| !url.is_empty()) else { return Ok(None) };
        let mut endpoint = reqwest::Url::parse(&url).map_err(|_| "invalid proxy gateway URL")?;
        if !matches!(endpoint.scheme(), "http" | "https") || endpoint.host().is_none()
            || !endpoint.username().is_empty() || endpoint.password().is_some()
        {
            return Err("invalid proxy gateway URL".into());
        }
        endpoint.set_path("/v1/proxies");
        endpoint.set_query(None);
        endpoint.set_fragment(None);
        let key = match env::var_os("DTEK_PROXY_GATEWAY_KEY_FILE") {
            Some(path) => std::fs::read_to_string(path)?,
            None => env::var("DTEK_PROXY_GATEWAY_KEY")?,
        };
        if key.trim().is_empty() { return Err("missing proxy gateway key".into()); }
        let mut key = reqwest::header::HeaderValue::from_str(key.trim())?;
        key.set_sensitive(true);
        let countries = allowed_countries(&env::var("DTEK_PROXY_COUNTRIES").unwrap_or_else(|_| "UA".into()))?;
        let client = reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(3)).build()?;
        Ok(Some(Self { endpoint, key, client, countries, state: Mutex::default() }))
    }

    pub(super) async fn routes(&self) -> Vec<(Route, reqwest::Client)> {
        let mut state = self.state.lock().await;
        if state.refresh_at.is_none_or(|at| at <= Instant::now()) {
            let list = async {
                let response = self.client.get(self.endpoint.clone()).header("X-Proxy-Key", self.key.clone()).send().await?;
                let bytes = Collector::response_bytes(response, 512_000).await?;
                Ok::<_, super::Error>(parse_routes(std::str::from_utf8(&bytes)?, &self.countries))
            }.await;
            if list.is_err() { eprintln!("official proxy pool: gateway unavailable"); }
            state.routes = list.unwrap_or_default();
            state.refresh_at = Some(Instant::now() + Duration::from_secs(30));
        }
        state.blocked.retain(|_, until| *until > Instant::now());
        state.take().into_iter().filter_map(|route| {
            let client = collector_client().timeout(Duration::from_secs(4))
                .proxy(route.proxy().ok()?).build().ok()?;
            Some((route, client))
        }).collect()
    }

    pub(super) async fn cooldown(&self, route: Route) {
        self.state.lock().await.blocked.insert(route, Instant::now() + PROXY_RETRY);
    }
}

impl State {
    fn take(&mut self) -> Vec<Route> {
        let len = self.routes.len();
        if len == 0 { return Vec::new(); }
        let first = self.next % len;
        self.next = (first + 1) % len;
        self.routes.iter().cycle().skip(first).take(len)
            .filter(|route| !self.blocked.contains_key(route)).take(MAX_ATTEMPTS).copied().collect()
    }
}

fn allowed_countries(input: &str) -> Result<HashSet<String>, &'static str> {
    let mut countries = HashSet::new();
    for raw in input.split(',') {
        let code = raw.trim().to_ascii_uppercase();
        if code == "EU" { countries.extend(EU.split_whitespace().map(str::to_owned)); }
        else if code.len() == 2 && code != "ZZ" && code.bytes().all(|c| c.is_ascii_uppercase()) {
            countries.insert(code);
        } else { return Err("invalid DTEK_PROXY_COUNTRIES"); }
    }
    Ok(countries)
}

fn parse_routes(input: &str, countries: &HashSet<String>) -> Vec<Route> {
    let mut seen = HashSet::new();
    let mut by_protocol: [VecDeque<Route>; 3] = Default::default();
    for line in input.lines() {
        let mut fields = line.split(';');
        let Some(address) = fields.next().and_then(|value| value.parse::<SocketAddr>().ok()) else { continue };
        if !fields.next().is_some_and(|country| countries.contains(country))
            || !public_ip(address.ip()) || address.port() == 0
        {
            continue;
        }
        let (protocol, scheme) = match fields.nth(1) {
            // The index uses HTTPS for an HTTP proxy capable of tunneling TLS.
            Some("HTTP" | "HTTPS") => (0, "http"),
            Some("SOCKS4") => (1, "socks4"),
            Some("SOCKS4A") => (1, "socks4a"),
            Some("SOCKS5" | "SOCKS5H") => (2, "socks5h"),
            _ => continue,
        };
        let route = Route { address, scheme };
        if by_protocol[protocol].len() < 512 && seen.insert(route) {
            by_protocol[protocol].push_back(route);
        }
    }
    let mut routes = Vec::new();
    while routes.len() < 512 && by_protocol.iter().any(|queue| !queue.is_empty()) {
        routes.extend(by_protocol.iter_mut().filter_map(VecDeque::pop_front).take(512 - routes.len()));
    }
    routes
}

fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            matches!(a, 1..=223) && !ip.is_private() && !ip.is_loopback() && !ip.is_link_local()
                && !(a == 100 && (64..=127).contains(&b))
                && !(a == 192 && b == 0 && matches!(c, 0 | 2))
                && !(a == 198 && matches!(b, 18 | 19))
                && !ip.is_documentation()
        }
        IpAddr::V6(ip) => {
            let [a, b, ..] = ip.segments();
            (a & 0xe000) == 0x2000 && (a, b) != (0x2001, 0x0db8) && a != 0x2002
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_legacy_feed_and_rotates_eligible_proxies() {
        let countries = allowed_countries("UA,EU").unwrap();
        let routes = parse_routes("8.8.8.8:443;UA;12;HTTPS\n1.1.1.1:443;PL;22;HTTPS\n9.9.9.9:443;GB;8;HTTPS\n127.0.0.1:3000;UA;0;HTTPS\n8.8.8.8:443;UA;12;HTTPS", &countries);
        assert_eq!(routes.len(), 2);
        let mut pool = State { routes: routes.clone(), ..Default::default() };
        assert_eq!(pool.take(), routes);
        assert_eq!(pool.take(), [routes[1], routes[0]]);
        pool.blocked.insert(routes[0], Instant::now() + PROXY_RETRY);
        assert_eq!(pool.take(), [routes[1]]);
    }

    #[test]
    fn mixes_protocols_even_when_the_feed_groups_them() {
        let countries = allowed_countries("UA,EU").unwrap();
        let routes = parse_routes(
            "8.8.8.8:80;UA;10;HTTP\n8.8.8.8:80;UA;10;HTTPS\n1.1.1.1:443;PL;12;HTTPS\n1.1.1.1:80;PL;12;HTTP\n8.8.8.8:80;UA;14;SOCKS4\n8.8.4.4:1080;DE;14;SOCKS4A\n9.9.9.9:1080;PL;16;SOCKS5\n8.8.4.4:1080;GB;18;SOCKS5",
            &countries,
        );
        assert_eq!(routes.iter().map(|route| route.scheme).collect::<Vec<_>>(),
            ["http", "socks4", "socks5h", "http", "socks4a", "http"]);
        assert!(routes.iter().all(|route| route.proxy().is_ok()));
        let mut pool = State { routes: routes.clone(), ..Default::default() };
        assert_eq!(pool.take(), routes[..MAX_ATTEMPTS]);
        pool.blocked.insert(routes[0], Instant::now() + PROXY_RETRY);
        assert_eq!(pool.take(), routes[1..1 + MAX_ATTEMPTS]);
    }
}
