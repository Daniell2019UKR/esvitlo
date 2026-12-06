use std::{collections::{HashMap, HashSet}, env, net::{IpAddr, SocketAddr}};

use super::{Collector, Duration, Instant, PROXY_RETRY, collector_client};
use tokio::sync::Mutex;

const EU: &str = "AT BE BG HR CY CZ DK EE FI FR DE GR HU IE IT LV LT LU MT NL PL PT RO SK SI ES SE";
const MAX_ATTEMPTS: usize = 4;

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
    routes: Vec<SocketAddr>,
    next: usize,
    blocked: HashMap<SocketAddr, Instant>,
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

    pub async fn routes(&self) -> Vec<(SocketAddr, reqwest::Client)> {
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
        state.take().into_iter().filter_map(|address| {
            let proxy = reqwest::Proxy::https(format!("http://{address}")).ok()?;
            Some((address, collector_client().timeout(Duration::from_secs(4)).proxy(proxy).build().ok()?))
        }).collect()
    }

    pub async fn cooldown(&self, address: SocketAddr) {
        self.state.lock().await.blocked.insert(address, Instant::now() + PROXY_RETRY);
    }
}

impl State {
    fn take(&mut self) -> Vec<SocketAddr> {
        let len = self.routes.len();
        if len == 0 { return Vec::new(); }
        let first = self.next % len;
        self.next = (first + 1) % len;
        self.routes.iter().cycle().skip(first).take(len)
            .filter(|address| !self.blocked.contains_key(address)).take(MAX_ATTEMPTS).copied().collect()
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

fn parse_routes(input: &str, countries: &HashSet<String>) -> Vec<SocketAddr> {
    let mut seen = HashSet::new();
    input.lines().filter_map(|line| {
        let mut fields = line.split(';');
        let address: SocketAddr = fields.next()?.parse().ok()?;
        let country = fields.next()?;
        let kind = fields.nth(1)?;
        (kind == "HTTPS" && countries.contains(country) && public_ip(address.ip()) && address.port() != 0 && seen.insert(address))
            .then_some(address)
    }).take(512).collect()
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
}
