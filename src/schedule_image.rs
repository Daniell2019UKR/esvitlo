use std::{fmt::Write, sync::LazyLock};

use resvg::{tiny_skia, usvg};
use serde_json::Value;

const WIDTH: u32 = 1080;
const MAX_HEIGHT: u32 = 6000;
const MARGIN: u32 = 36;
const BACKGROUND: &str = "#101725";
const TEXT: &str = "#f0f4f9";
const MUTED: &str = "#a9b4c4";
const GREEN: &str = "#53e78d";
const OFF: &str = "#f14550";
const ON: &str = "#203d30";
const UNKNOWN: &str = "#303a49";
const MARK: &str = include_str!("../public/brand/mark.js");

static FONTS: LazyLock<usvg::Options<'static>> = LazyLock::new(|| {
    let mut options = usvg::Options { font_family: "DejaVu Sans".into(), ..Default::default() };
    options.fontdb_mut().load_system_fonts();
    options.fontdb_mut().set_sans_serif_family("DejaVu Sans");
    options
});

pub fn render(photo: &Value) -> Option<Vec<u8>> {
    let (body, height) = svg(photo)?;
    let tree = usvg::Tree::from_str(&body, &FONTS).ok()?;
    let mut pixmap = tiny_skia::Pixmap::new(WIDTH, height)?;
    resvg::render(&tree, tiny_skia::Transform::identity(), &mut pixmap.as_mut());
    pixmap.encode_png().ok()
}

fn escape(value: &str) -> String {
    value.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn text(svg: &mut String, x: u32, y: u32, size: u32, color: &str, label: &str) {
    let _ = write!(svg, r#"<text x="{x}" y="{y}" font-size="{size}" fill="{color}">{}</text>"#, escape(label));
}

fn bold(svg: &mut String, x: u32, y: u32, size: u32, color: &str, label: &str) {
    svg.push_str(r#"<g font-weight="bold">"#);
    text(svg, x, y, size, color, label);
    svg.push_str("</g>");
}

fn rect(svg: &mut String, x: u32, y: u32, width: u32, height: u32, style: &str) {
    let _ = write!(svg, r#"<rect x="{x}" y="{y}" width="{width}" height="{height}" {style}/>"#);
}

fn fill(svg: &mut String, x: u32, y: u32, width: u32, height: u32, color: &str) {
    rect(svg, x, y, width, height, &format!(r#"fill="{color}""#));
}

fn accent(value: Option<bool>) -> &'static str {
    match value { Some(true) => "#57ff8d", Some(false) => "#ff727d", None => "#aab6c6" }
}

fn color(value: Option<bool>) -> &'static str {
    match value { Some(true) => ON, Some(false) => OFF, None => UNKNOWN }
}

fn slot_time(slot: usize) -> String { format!("{:02}:{:02}", slot / 2, slot % 2 * 30) }

fn duration(half_hours: usize) -> String {
    match (half_hours / 2, half_hours % 2) {
        (0, _) => "30 хв".into(),
        (hours, 0) => format!("{hours} год"),
        (hours, _) => format!("{hours} год 30 хв"),
    }
}

fn wrap_notice(message: &str) -> Vec<String> {
    const WIDTH_LIMIT: u32 = WIDTH - 2 * MARGIN - 52;
    let width = |ch| match ch {
        ' ' | 'і' | 'ї' | 'І' | 'I' | 'i' | 'l' | '.' | ',' | '!' | ':' | '\'' => 7,
        'Ж' | 'Ш' | 'Щ' | 'М' | 'Ю' | 'Ф' | 'ж' | 'ш' | 'щ' | 'W' | 'M' | 'm' | 'w' => 19,
        'А'..='Я' | 'A'..='Z' | 'Є' | 'Ї' => 15,
        'а'..='я' | 'a'..='z' | '0'..='9' | 'є' => 13,
        _ => 19,
    };
    let mut lines = Vec::new();
    let mut line = String::new();
    let mut used = 0;
    for word in message.split_whitespace() {
        let word_width: u32 = word.chars().map(width).sum();
        if used != 0 {
            if used + width(' ') + word_width > WIDTH_LIMIT {
                lines.push(std::mem::take(&mut line));
                used = 0;
            } else {
                line.push(' ');
                used += width(' ');
            }
        }
        for ch in word.chars() {
            if used + width(ch) > WIDTH_LIMIT {
                lines.push(std::mem::take(&mut line));
                used = 0;
            }
            line.push(ch);
            used += width(ch);
        }
    }
    if !line.is_empty() { lines.push(line); }
    lines
}

fn svg(photo: &Value) -> Option<(String, u32)> {
    let day = &photo["day"];
    let date = day["date"].as_str()?;
    let groups = day["groups"].as_object()?;
    let selected = photo["groups"].as_array()?;
    let rows = groups.iter().filter(|(name, _)| selected.is_empty() || selected.iter().any(|group| group.as_str() == Some(name.as_str())))
        .collect::<Vec<_>>();
    if rows.is_empty() { return None; }
    let mut body = String::new();
    if let Some((_, outline)) = MARK.split_once("const path='")
        && let Some((outline, _)) = outline.split_once('\'')
    {
        let _ = write!(body, r##"<path d="{outline}" fill="#48df87" transform="translate(45 48) scale(.025)"/>"##);
    }
    bold(&mut body, 74, 52, 25, GREEN, "єСвітло · Графік відключень");
    fill(&mut body, MARGIN, 73, WIDTH - 2 * MARGIN, 1, "#354157");
    bold(&mut body, MARGIN, 119, 34, TEXT, photo["regionName"].as_str().unwrap_or("Графік відключень"));
    let day_title = photo["dayTitle"].as_str().unwrap_or("Графік");
    text(&mut body, MARGIN, 158, 22, MUTED, &format!("{day_title} · {}", date.split('-').rev().collect::<Vec<_>>().join(".")));
    let mut y = 182;
    if photo["emergency"]["active"] == true {
        let emergency = &photo["emergency"];
        let message = emergency["message"].as_str().filter(|message| !message.trim().is_empty())
            .unwrap_or("Плановий графік може не діяти.");
        let mut lines = wrap_notice(message);
        if emergency["stale"] == true {
            lines.insert(0, "Збережене попередження оператора".into());
        }
        let height = 24 + 27 * lines.len() as u32;
        rect(&mut body, MARGIN, y, WIDTH - 2 * MARGIN, height,
            r##"fill="#571d28" stroke="#ee5c69""##);
        for (index, line) in lines.iter().enumerate() {
            text(&mut body, MARGIN + 16, y + 29 + index as u32 * 27, 19, "#ffe2e5", line);
        }
        y += height + 22;
    }
    let timeline = photo["view"] == "scale" || photo["view"] == "chart" || rows.len() > 12;
    let two_columns = !timeline && rows.len() > 1;
    let mut row_start = y;
    let mut left_end = y;
    if timeline {
        for hour in (0..=24).step_by(2) {
            text(&mut body, 125 + hour * 36, y + 17, 13, MUTED, &format!("{hour:02}"));
        }
        y += 28;
    }
    let chart_top = y;
    let current = photo["currentSlot"].as_u64().filter(|slot| *slot < 48).map(|slot| slot as usize);
    for (index, (name, data)) in rows.into_iter().enumerate() {
        let value = |i: usize| data[i].as_bool();
        let old = &photo["previousDay"]["groups"][name];
        let changed = |i: usize| old.is_array() && old[i].as_bool() != value(i);
        if timeline {
            let mut change_start = 0;
            let group_changed = (0..48).any(changed);
            bold(&mut body, MARGIN, y + 28, 23, if group_changed { GREEN } else { TEXT }, name);
            if group_changed {
                let cy = y + 20;
                let _ = write!(body, r#"<circle cx="102" cy="{cy}" r="4" fill="{GREEN}"/>"#);
            }
            for slot in 0..48 {
                let x = 125 + slot as u32 * 18;
                let style = format!(r#"fill="{}"{}"#, color(value(slot)),
                    if current.is_some_and(|current| slot < current) { r#" opacity=".55""# } else { "" });
                rect(&mut body, x, y, 17, 40, &style);
            }
            while change_start < 48 {
                let mut end = change_start + 1;
                if changed(change_start) {
                    while end < 48 && changed(end) && value(end) == value(change_start) { end += 1; }
                    let x = 125 + change_start as u32 * 18;
                    rect(&mut body, x + 1, y + 1, (end - change_start) as u32 * 18 - 2, 38,
                        &format!(r#"rx="4" fill="none" stroke="{}" stroke-width="3""#, accent(value(change_start))));
                }
                change_start = end;
            }
            y += 49;
        } else {
            let right = two_columns && index % 2 == 1;
            if two_columns && !right { row_start = y; }
            if right { left_end = y; y = row_start; }
            let x = if right { 549 } else { MARGIN };
            let width = if two_columns { 495 } else { WIDTH - 2 * MARGIN };
            bold(&mut body, x, y + 25, 23, TEXT, &format!("Черга {name}"));
            y += 40;
            let mut start = 0;
            while start < 48 {
                let mut end = start + 1;
                while end < 48 && value(start) == value(end) && changed(start) == changed(end) { end += 1; }
                let status = match value(start) { Some(true) => "Світло є", Some(false) => "Світла немає", None => "Немає даних" };
                let style = match value(start) { Some(true) => ON, Some(false) => "#512630", None => UNKNOWN };
                let current = current.is_some_and(|slot| (start..end).contains(&slot));
                let border = if changed(start) { accent(value(start)) } else if current { TEXT } else { style };
                let change_label = match value(start) { Some(true) => "Скасовано відключення", Some(false) => "Додано відключення", None => "Дані зникли" };
                let label = match (current, changed(start)) {
                    (true, true) => format!("{status} · зараз · {change_label}"),
                    (true, false) => format!("{status} · зараз"),
                    (false, true) => format!("{status} · {change_label}"),
                    _ => status.into(),
                };
                let label_color = match value(start) { Some(true) => "#d6f5e2", Some(false) => "#ffd4d7", None => "#d6deea" };
                let card_height = 78;
                rect(&mut body, x, y, width, card_height, &format!(r#"rx="14" fill="{style}" stroke="{border}" stroke-width="2""#));
                bold(&mut body, x + 18, y + 34, 29, label_color, &format!("{}–{}", slot_time(start), slot_time(end)));
                text(&mut body, x + 18, y + 62, if two_columns { 17 } else { 20 }, label_color, &label);
                let duration_x = x + width - 85;
                let duration_y = y + card_height / 2;
                let _ = write!(body, r#"<text x="{duration_x}" y="{duration_y}" text-anchor="middle" dominant-baseline="central" font-size="18" fill="{label_color}">{}</text>"#, duration(end - start));
                start = end;
                y += card_height + 8;
                if y > MAX_HEIGHT - 130 { return None; }
            }
            if right { y = y.max(left_end); }
        }
    }
    if timeline && let Some(slot) = current {
        fill(&mut body, 125 + slot as u32 * 18, chart_top, 2, y - chart_top - 9, GREEN);
    }
    y += 15;
    for (x, color, label) in [(36, OFF, "Світла немає"), (210, ON, "Світло є"), (350, UNKNOWN, "Немає даних")] {
        fill(&mut body, x, y, 18, 18, color);
        text(&mut body, x + 27, y + 15, 16, MUTED, label);
    }
    text(&mut body, MARGIN, y + 49, 15, MUTED, "Час київський. Під час аварійних та екстрених відключень графік може не діяти.");
    let height = y + 75;
    if height > MAX_HEIGHT { return None; }
    Some((format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="{WIDTH}" height="{height}" font-family="DejaVu Sans"><rect width="{WIDTH}" height="{height}" fill="{BACKGROUND}"/>{body}</svg>"#), height))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn timeline_has_one_continuous_line_and_marks_only_the_changed_group() {
        let slots = vec![json!(true); 48];
        let mut old = slots.clone();
        old[2] = json!(false);
        let mut photo = json!({
            "view":"scale","currentSlot":12,"groups":[],
            "day":{"date":"2026-12-08","groups":{"1.1":slots,"2.2":slots}},
            "previousDay":{"groups":{"1.1":old,"2.2":slots}},
        });
        let (drawing, _) = svg(&photo).unwrap();
        assert!(drawing.contains(r##"<rect x="341" y="210" width="2" height="89" fill="#53e78d"/>"##));
        assert_eq!(drawing.matches("<circle ").count(), 1);
        photo["currentSlot"] = Value::Null;
        assert!(!svg(&photo).unwrap().0.contains(r#"<rect x="341" y="210" width="2" height="89""#));
    }

    #[test]
    fn renders_the_operator_message_and_keeps_its_stale_label() {
        let mut photo = json!({
            "view":"intervals","dayTitle":"Завтра","regionName":"Одеса та область",
            "day":{"date":"2026-12-16","groups":{"4.2":(0..48).map(|i| i >= 16).collect::<Vec<_>>() }},
            "groups":["4.2"],
            "emergency":{"active":true,"stale":true,"message":
                "Шановні клієнти! Через аварію в мережі знеструмлено частину Ізмаїльського району. Дотримуйтеся вказівок оператора."}
        });
        let (with_notice, height) = svg(&photo).unwrap();
        assert!(with_notice.contains("Шановні клієнти!"));
        assert!(with_notice.contains("Ізмаїльського"));
        assert!(with_notice.contains("району."));
        assert!(with_notice.contains("Збережене попередження оператора"));
        assert_eq!(wrap_notice(&"Ж".repeat(130)).len(), 3);
        if let Some(dir) = std::env::var_os("ESVITLO_RENDER_CHECK_PATH") {
            std::fs::write(std::path::Path::new(&dir).join("telegram-operator-notice.png"), render(&photo).unwrap()).unwrap();
        }
        photo["emergency"]["stale"] = json!(false);
        let (fresh, fresh_height) = svg(&photo).unwrap();
        assert!(!fresh.contains("Збережене попередження"));
        assert_eq!(height - fresh_height, 27);
    }

    #[test]
    fn renders_both_schedule_formats_as_png() {
        let slots = (0..48).map(|i| if i < 8 { json!(false) } else if i < 41 { json!(true) } else { Value::Null }).collect::<Vec<_>>();
        let mut photo = json!({
            "view":"intervals","currentSlot":12,"regionName":"Одеса та область",
            "groups":["1.1"],"day":{"date":"2026-12-05","groups":{"1.1":slots,"2.2":slots}},
        });
        for view in ["intervals", "scale"] {
            photo["view"] = json!(view);
            let png = render(&photo).unwrap();
            assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
            if let Some(dir) = std::env::var_os("ESVITLO_RENDER_CHECK_PATH") {
                std::fs::write(std::path::Path::new(&dir).join(format!("telegram-{view}.png")), png).unwrap();
            }
        }
    }
}
