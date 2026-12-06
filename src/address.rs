use std::{collections::BTreeSet, error::Error, time::{Duration, Instant}};

use icu_normalizer::ComposingNormalizer;
use serde_json::Value;
use tokio::sync::Mutex;

pub const CEK_SOURCE: &str =
    "https://cek.dp.ua/index.php/cpojivaham/pobutovi-spozhyvachi/viznachennya-chergy.html";
pub const MYKOLAIV_SOURCE: &str = "https://off.energy.mk.ua/";
pub const ODESA_SOURCE: &str = "https://www.dtek-oem.com.ua/ua/shutdowns";
const MAX_CATALOG_BYTES: usize = 8 * 1024 * 1024;
const CITY_PREFIXES: &[&str] = &["м.", "с.", "смт.", "смт", "с-ще"];
const STREET_PREFIXES: &[&str] = &["вул.", "пров.", "просп.", "пл."];
type UpstreamError = Box<dyn Error + Send + Sync>;

fn evict_expired<T>(cache: &Mutex<Option<(Instant, Option<T>)>>) {
    if let Ok(mut cache) = cache.try_lock()
        && cache.as_ref().is_some_and(|(expires, _)| Instant::now() >= *expires)
    {
        *cache = None;
    }
}

pub struct Operators {
    client: reqwest::Client,
    mykolaiv: Mutex<Option<(Instant, Option<Vec<Value>>)>>,
    odesa: Mutex<Option<(Instant, Option<OdesaCatalog>)>>,
}

struct OdesaCatalog {
    csrf: String,
    cookies: String,
    streets: Value,
}

impl Operators {
    pub fn evict_expired(&self) {
        evict_expired(&self.mykolaiv);
        evict_expired(&self.odesa);
    }
    pub fn new() -> Result<Self, reqwest::Error> {
        let client = reqwest::Client::builder()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(5))
            .build()?;
        Ok(Self { client, mykolaiv: Mutex::new(None), odesa: Mutex::new(None) })
    }

    pub async fn resolve(&self, region: &str, input: &Value) -> Option<Vec<String>> {
        let lookup = async {
            if region == "o" { self.odesa(input).await } else { self.mykolaiv(input).await }
        };
        match tokio::time::timeout(Duration::from_secs(15), lookup).await {
            Ok(Ok(groups)) => Some(groups),
            Ok(Err(_)) => {
                eprintln!("address catalog {region}: provider response unavailable");
                None
            }
            Err(_) => {
                eprintln!("address catalog {region}: lookup timed out");
                None
            }
        }
    }

    async fn mykolaiv(&self, input: &Value) -> Result<Vec<String>, UpstreamError> {
        let settlements = {
            let mut cache = self.mykolaiv.lock().await;
            if cache.as_ref().is_none_or(|(expiry, _)| Instant::now() >= *expiry) {
                let catalog = self.mykolaiv_cities().await.ok();
                let ttl = if catalog.is_some() { 3600 } else { 60 };
                *cache = Some((Instant::now() + Duration::from_secs(ttl), catalog));
            }
            let cities = cache.as_ref().and_then(|(_, rows)| rows.as_ref()).ok_or("missing settlements")?;
            let city = without_prefix(input["city"].as_str().unwrap_or_default(), CITY_PREFIXES);
            matching_ids(cities, "naznaspunkt", "idnaspunkt", &city, CITY_PREFIXES)
        };
        let streets = self.mykolaiv_rows(settlements, "ns", "street").await?;
        let street = without_prefix(input["street"].as_str().unwrap_or_default(), STREET_PREFIXES);
        let streets = matching_ids(&streets, "nazstreet", "idstreet", &street, STREET_PREFIXES);
        let houses = self.mykolaiv_rows(streets, "street", "dom").await?;
        let house = normalize(input["house"].as_str().unwrap_or_default());
        let houses = matching_ids(&houses, "nazdom", "iddom", &house, &[]);
        let queues = self.mykolaiv_rows(houses, "dom", "outage-queue").await?;
        Ok(mykolaiv_groups(&queues))
    }

    async fn mykolaiv_rows(&self, ids: BTreeSet<i64>, prefix: &str, suffix: &str) -> Result<Vec<Value>, UpstreamError> {
        let ids: Vec<_> = ids.into_iter().collect();
        let mut result = Vec::new();
        for batch in ids.chunks(6) {
            let mut requests = tokio::task::JoinSet::new();
            for id in batch {
                let client = self.client.clone();
                let url = format!("{MYKOLAIV_SOURCE}api/addr/{prefix}/{id}/{suffix}");
                requests.spawn(async move { json_rows(client.get(url).send().await?).await });
            }
            while let Some(rows) = requests.join_next().await {
                result.extend(rows??);
            }
        }
        Ok(result)
    }

    async fn mykolaiv_cities(&self) -> Result<Vec<Value>, UpstreamError> {
        let branches = json_rows(self.client.get(format!("{MYKOLAIV_SOURCE}api/addr/filii")).send().await?).await?;
        let ids = branches.iter().filter_map(|row| safe_id(&row["idfilial"])).collect();
        self.mykolaiv_rows(ids, "filii", "ns").await
    }

    async fn odesa_catalog(&self) -> Result<OdesaCatalog, UpstreamError> {
        let response = self.client.get(ODESA_SOURCE).send().await?;
        let cookies = response.headers().get_all(reqwest::header::SET_COOKIE).iter()
            .filter_map(|header| header.to_str().ok())
            .filter_map(|value| value.split(';').next())
            .collect::<Vec<_>>().join("; ");
        let body = read_body(response).await?;
        let csrf = std::str::from_utf8(&body)?.split_once("<meta name=\"csrf-token\" content=\"")
            .and_then(|(_, tail)| tail.split_once('"')).map(|(csrf, _)| csrf)
            .filter(|csrf| !csrf.is_empty()).ok_or("missing address form token")?.to_owned();
        if cookies.is_empty() { return Err("missing address form session".into()); }
        let mut catalog = OdesaCatalog { csrf, cookies, streets: Value::Null };
        let data = self.odesa_data(&catalog, "getStreets", &[]).await?;
        catalog.streets = data.get("streets").filter(|value| value.is_object()).cloned().ok_or("missing street catalog")?;
        Ok(catalog)
    }

    async fn odesa_data(&self, catalog: &OdesaCatalog, method: &str, fields: &[(&str, &str)]) -> Result<Value, UpstreamError> {
        let body = {
            let mut form = url::form_urlencoded::Serializer::new(String::new());
            form.append_pair("method", method);
            for (index, (name, value)) in fields.iter().enumerate() {
                form.append_pair(&format!("data[{index}][name]"), name);
                form.append_pair(&format!("data[{index}][value]"), value);
            }
            form.finish()
        };
        let response = self.client.post("https://www.dtek-oem.com.ua/ua/ajax")
            .header(reqwest::header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header(reqwest::header::COOKIE, &catalog.cookies)
            .header(reqwest::header::REFERER, ODESA_SOURCE)
            .header("X-Requested-With", "XMLHttpRequest")
            .header("X-CSRF-Token", &catalog.csrf)
            .body(body)
            .send().await?;
        let data: Value = serde_json::from_slice(&read_body(response).await?)?;
        if data["result"] != true { return Err("address operator rejected request".into()); }
        Ok(data)
    }

    async fn odesa(&self, input: &Value) -> Result<Vec<String>, UpstreamError> {
        let mut cache = self.odesa.lock().await;
        if cache.as_ref().is_none_or(|(expiry, _)| Instant::now() >= *expiry) {
            let catalog = self.odesa_catalog().await.ok();
            let ttl = if catalog.is_some() { 900 } else { 60 };
            *cache = Some((Instant::now() + Duration::from_secs(ttl), catalog));
        }
        let catalog = cache.as_ref().and_then(|(_, catalog)| catalog.as_ref()).ok_or("missing street catalog")?;
        let city = without_prefix(input["city"].as_str().unwrap_or_default(), CITY_PREFIXES);
        let street = without_prefix(input["street"].as_str().unwrap_or_default(), STREET_PREFIXES);
        let house = normalize(input["house"].as_str().unwrap_or_default());
        let mut groups = BTreeSet::new();
        for (town, roads) in entries(&catalog.streets).filter(|(name, _)| without_prefix(name, CITY_PREFIXES) == city) {
            for road in roads.as_array().into_iter().flatten().filter_map(Value::as_str) {
                if without_prefix(road, STREET_PREFIXES) != street { continue; }
                let data = self.odesa_data(catalog, "getHomeNum", &[("city", town), ("street", road)]).await?;
                groups.extend(odesa_groups(&data["data"], &house));
            }
        }
        Ok(groups.into_iter().collect())
    }
}

async fn read_body(mut response: reqwest::Response) -> Result<Vec<u8>, UpstreamError> {
    if !response.status().is_success() { return Err("unsuccessful provider response".into()); }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if body.len() + chunk.len() > MAX_CATALOG_BYTES {
            return Err("catalog exceeds size limit".into());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

async fn json_rows(response: reqwest::Response) -> Result<Vec<Value>, UpstreamError> {
    Ok(serde_json::from_slice(&read_body(response).await?)?)
}

fn safe_id(value: &Value) -> Option<i64> {
    value.as_i64().filter(|id| id.unsigned_abs() <= 9_007_199_254_740_991)
}

fn matching_ids(rows: &[Value], name: &str, id: &str, expected: &str, prefixes: &[&str]) -> BTreeSet<i64> {
    rows.iter().filter_map(|row| {
        (without_prefix(row[name].as_str()?, prefixes) == expected).then(|| safe_id(&row[id])).flatten()
    }).collect()
}

fn valid_group(value: &str) -> bool {
    matches!(value.as_bytes(), [b'1'..=b'6', b'.', b'1'..=b'2'])
}

fn mykolaiv_groups(rows: &[Value]) -> Vec<String> {
    rows.iter().filter(|row| row["outageType"]["name"] == "ГПВ")
        .filter_map(|row| row["outage"]["name"].as_str())
        .filter(|name| valid_group(name))
        .map(str::to_owned).collect::<BTreeSet<_>>().into_iter().collect()
}

fn odesa_groups(data: &Value, expected_house: &str) -> BTreeSet<String> {
    entries(data).filter(|(number, _)| normalize(number) == expected_house)
        .flat_map(|(_, house)| house["sub_type_reason"].as_array().into_iter().flatten())
        .filter_map(|reason| reason.as_str()?.strip_prefix("GPV"))
        .filter(|name| valid_group(name))
        .map(str::to_owned).collect()
}

pub struct Cek {
    client: reqwest::Client,
    cache: Mutex<Option<(Instant, Option<Value>)>>,
}

impl Cek {
    pub fn evict_expired(&self) {
        evict_expired(&self.cache);
    }
    pub fn new() -> Result<Self, reqwest::Error> {
        let client = reqwest::Client::builder()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(8))
            .build()?;
        Ok(Self { client, cache: Mutex::new(None) })
    }

    pub async fn resolve(&self, input: &Value) -> Option<Vec<String>> {
        let mut cache = self.cache.lock().await;
        if let Some((expires, catalog)) = &*cache {
            if Instant::now() < *expires {
                return catalog.as_ref().map(|catalog| resolve_cek(catalog, input));
            }
        }
        let (catalog, ttl) = match self.fetch().await {
            Ok(catalog) => (Some(catalog), 3600),
            Err(error) => {
                eprintln!("CEK address catalog: {error}");
                (None, 60)
            }
        };
        let groups = catalog.as_ref().map(|catalog| resolve_cek(catalog, input));
        *cache = Some((Instant::now() + Duration::from_secs(ttl), catalog));
        groups
    }

    async fn fetch(&self) -> Result<Value, UpstreamError> {
        let body = read_body(self.client.get(CEK_SOURCE).send().await?).await?;
        parse_catalog(std::str::from_utf8(&body)?).ok_or_else(|| "missing or invalid catalog".into())
    }
}

fn parse_catalog(page: &str) -> Option<Value> {
    for (name_at, _) in page.match_indices("locations") {
        let before = page[..name_at].trim_end();
        let Some(prefix) = before.strip_suffix("const") else { continue };
        if before.len() == name_at || prefix.ends_with(|c: char| c.is_alphanumeric() || c == '_' || c == '$') {
            continue;
        }
        let Some(raw) = page[name_at + "locations".len()..].trim_start().strip_prefix('=') else { continue };
        let raw = raw.trim_start();
        let mut json = serde_json::Deserializer::from_str(raw).into_iter::<Value>();
        if let Some(Ok(catalog)) = json.next() {
            if raw[json.byte_offset()..].trim_start().starts_with(';')
                && catalog.as_object().is_some_and(|cities| !cities.is_empty() && cities.values().all(Value::is_object))
            {
                return Some(catalog);
            }
        }
    }
    None
}

fn normalize(value: &str) -> String {
    let nfc = ComposingNormalizer::new_nfc().normalize(value).to_lowercase();
    nfc.replace(['’', 'ʼ', '`'], "'")
        .split(is_js_whitespace)
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn is_js_whitespace(c: char) -> bool {
    c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}')
}

fn without_prefix(value: &str, prefixes: &[&str]) -> String {
    let normalized = normalize(value);
    match prefixes.iter().find_map(|prefix| normalized.strip_prefix(prefix)) {
        Some(rest) => rest.trim_start().to_owned(),
        None => normalized,
    }
}

fn entries(value: &Value) -> impl Iterator<Item = (&String, &Value)> {
    value.as_object().into_iter().flatten()
}

fn resolve_cek(catalog: &Value, input: &Value) -> Vec<String> {
    let city = without_prefix(input["city"].as_str().unwrap_or_default(), CITY_PREFIXES);
    let street = without_prefix(input["street"].as_str().unwrap_or_default(), STREET_PREFIXES);
    let house = normalize(input["house"].as_str().unwrap_or_default());
    let mut groups = BTreeSet::new();
    for (_, streets) in entries(catalog).filter(|(name, _)| without_prefix(name, CITY_PREFIXES) == city) {
        for (_, houses) in entries(streets).filter(|(name, _)| without_prefix(name, STREET_PREFIXES) == street) {
            for (_, label) in entries(houses).filter(|(number, _)| normalize(number) == house) {
                let Some(label) = label.as_str() else { continue };
                let bytes = label.as_bytes();
                for (index, group) in bytes.windows(3).enumerate() {
                    let blocked = |byte: &u8| byte.is_ascii_digit() || *byte == b'.';
                    if matches!(group, [b'1'..=b'6', b'.', b'1'..=b'2'])
                        && !index.checked_sub(1).and_then(|i| bytes.get(i)).is_some_and(blocked)
                        && !bytes.get(index + 3).is_some_and(blocked)
                    {
                        groups.insert(label[index..index + 3].to_owned());
                    }
                }
            }
        }
    }
    groups.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn matches_normalized_address_and_deduplicates_valid_groups() {
        let catalog = parse_catalog(r#"<script>const locations = {"м. Тестове":{"вул. Їжаківська":{"12ʼа":"Черги 4.2, 2.1 або 4.2.1 і 16.2, ще 4.2"}}, "Тестове":{"Їжаківська":{"12'А":"1.2"}}};</script>"#).unwrap();
        let mut input = json!({"city":"ТЕСТОВЕ", "street":"  І\u{308}жаківська ", "house":"12’А"});
        assert_eq!(resolve_cek(&catalog, &input), ["1.2", "2.1", "4.2"]);
        input["house"] = json!("13");
        assert!(resolve_cek(&catalog, &input).is_empty());
    }

    #[test]
    fn rejects_missing_or_incompatible_catalog() {
        assert!(parse_catalog("const locations = fetch('other');").is_none());
        assert!(parse_catalog("const locations = {};").is_none());
        assert!(parse_catalog("const locations = {\"city\": false};").is_none());
    }

    #[test]
    fn takes_only_valid_hourly_queues_from_both_address_operators() {
        let rows = json!([
            {"outageType":{"name":"ГПВ"}, "outage":{"name":"3.2"}},
            {"outageType":{"name":"ГАВ"}, "outage":{"name":"2.1"}},
            {"outageType":{"name":"ГПВ"}, "outage":{"name":"13.2"}},
            {"outageType":{"name":"ГПВ"}, "outage":{"name":"3.2"}}
        ]);
        assert_eq!(mykolaiv_groups(rows.as_array().unwrap()), ["3.2"]);
        let data = json!({
            "5’а":{"sub_type_reason":["GPV3.2","GPV1.1","GAV2.2","GPV13.2"]},
            "5":{"sub_type_reason":["GPV4.2"]}
        });
        assert_eq!(odesa_groups(&data, "5'а").into_iter().collect::<Vec<_>>(), ["1.1", "3.2"]);
        let cities = json!([
            {"naznaspunkt":"м. Тестове","idnaspunkt":1},
            {"naznaspunkt":"ТЕСТОВЕ","idnaspunkt":1},
            {"naznaspunkt":"Тестове","idnaspunkt":"2"}
        ]);
        assert_eq!(matching_ids(cities.as_array().unwrap(), "naznaspunkt", "idnaspunkt", "тестове", CITY_PREFIXES), BTreeSet::from([1]));
    }
}
