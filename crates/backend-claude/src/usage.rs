//! Normalization of Claude subscription limits into [`UsageSnapshot`].
//! Pure functions, no I/O.

use agentdeck_core::{AgentKind, Severity, UsageSnapshot, UsageWindow};
use serde_json::Value;

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Parse an RFC 3339 timestamp (`2026-12-18T20:00:00Z`, `...00.123+02:00`) to Unix milliseconds.
pub fn parse_rfc3339_ms(s: &str) -> Option<i64> {
    let s = s.trim();
    let (date, rest) = s.split_once(['T', 't', ' '])?;
    let mut d = date.split('-');
    let y: i64 = d.next()?.parse().ok()?;
    let mo: i64 = d.next()?.parse().ok()?;
    let da: i64 = d.next()?.parse().ok()?;
    if d.next().is_some() || !(1..=12).contains(&mo) || !valid_day(y, mo, da) {
        return None;
    }
    // split time and zone
    let zpos = rest.find(['Z', 'z', '+', '-']);
    let (time, zone) = match zpos {
        Some(i) => rest.split_at(i),
        None => (rest, "Z"),
    };
    let (hms, frac) = match time.split_once('.') {
        Some((a, b)) => (a, b),
        None => (time, ""),
    };
    let mut t = hms.split(':');
    let h: i64 = t.next()?.parse().ok()?;
    let mi: i64 = t.next()?.parse().ok()?;
    let se: i64 = t.next().unwrap_or("0").parse().ok()?;
    if h > 23 || mi > 59 || se > 60 {
        return None;
    }
    let mut ms = 0i64;
    if !frac.is_empty() {
        if !frac.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let f: String = frac.chars().chain("000".chars()).take(3).collect();
        ms = f.parse().ok()?;
    }
    let offset_s = match zone {
        "Z" | "z" => 0,
        z => {
            let sign = if z.starts_with('-') { -1 } else { 1 };
            let body = &z[1..];
            let (oh, om) = if let Some((h, m)) = body.split_once(':') {
                (h, m)
            } else if body.len() == 4 && body.bytes().all(|b| b.is_ascii_digit()) {
                (&body[..2], &body[2..])
            } else if body.len() == 2 && body.bytes().all(|b| b.is_ascii_digit()) {
                (body, "0")
            } else {
                return None;
            };
            let oh: i64 = oh.parse().ok()?;
            let om: i64 = om.parse().ok()?;
            if oh > 23 || om > 59 {
                return None;
            }
            sign * (oh * 3600 + om * 60)
        }
    };
    // days from civil (Howard Hinnant)
    let yy = if mo <= 2 { y - 1 } else { y };
    let era = yy.div_euclid(400);
    let yoe = yy - era * 400;
    let doy = (153 * (if mo > 2 { mo - 3 } else { mo + 9 }) + 2) / 5 + da - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(((days * 86400 + h * 3600 + mi * 60 + se - offset_s) * 1000) + ms)
}

fn severity_from_str(s: &str) -> Severity {
    match s {
        "critical" | "rejected" | "exceeded" => Severity::Critical,
        "warning" | "allowed_warning" => Severity::Warning,
        _ => Severity::Normal,
    }
}

fn title(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

fn valid_day(y: i64, mo: i64, da: i64) -> bool {
    let leap = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    let dim = match mo {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    (1..=dim).contains(&da)
}

/// Human label for a `get_usage` limit entry. Session and weekly stay distinct (`5h` / `7d`).
pub fn limit_label(kind: &str, group: &str, scope: Option<&str>) -> String {
    let base = match (kind, group) {
        ("session" | "five_hour", _) | (_, "session") => return "5h".into(),
        ("weekly_all" | "seven_day", _) => return "7d".into(),
        (_, "weekly") => "7d",
        _ => "",
    };
    // Scoped limit: prefer the kind suffix ("weekly_opus" -> "Opus"), else the scope.
    let suffix = kind
        .strip_prefix("weekly_")
        .or_else(|| kind.strip_prefix("seven_day_"))
        .filter(|s| !s.is_empty())
        .or(scope.filter(|s| !s.is_empty() && *s != "all"));
    match (base, suffix) {
        ("", Some(s)) => title(&s.replace('_', " ")),
        ("", None) => title(&kind.replace('_', " ")),
        (b, Some(s)) => format!("{b} · {}", title(&s.replace('_', " "))),
        (b, None) => b.to_string(),
    }
}

/// `get_usage` control response (`response.response`) -> snapshot.
pub fn from_get_usage(resp: &Value, fetched_at_ms: i64) -> Option<UsageSnapshot> {
    let limits = resp.pointer("/rate_limits/limits")?.as_array()?;
    let windows = limits
        .iter()
        .filter_map(|l| {
            let kind = l.get("kind").and_then(Value::as_str).unwrap_or_default();
            let group = l.get("group").and_then(Value::as_str).unwrap_or_default();
            let scope = l.get("scope").and_then(Value::as_str);
            let pct = l
                .get("percent_precise")
                .and_then(Value::as_f64)
                .or_else(|| l.get("percent").and_then(Value::as_f64))?;
            Some(UsageWindow {
                label: limit_label(kind, group, scope),
                used_percent: pct as f32,
                resets_at_ms: l
                    .get("resets_at")
                    .and_then(Value::as_str)
                    .and_then(parse_rfc3339_ms),
                severity: l
                    .get("severity")
                    .and_then(Value::as_str)
                    .map(severity_from_str)
                    .unwrap_or_default(),
            })
        })
        .collect::<Vec<_>>();
    if windows.is_empty() {
        return None;
    }
    Some(UsageSnapshot {
        agent: AgentKind::Claude,
        plan: resp
            .get("subscription_type")
            .and_then(Value::as_str)
            .map(String::from),
        windows,
        fetched_at_ms,
    })
}

/// `rate_limit_event.rate_limit_info` -> snapshot (None when no `unifiedWindows`).
pub fn from_rate_limit_info(info: &Value, fetched_at_ms: i64) -> Option<UsageSnapshot> {
    let uw = info.get("unifiedWindows")?.as_object()?;
    let mut windows = Vec::new();
    for (key, label) in [("five_hour", "5h"), ("seven_day", "7d")] {
        let Some(w) = uw.get(key) else { continue };
        let Some(u) = w.get("utilization").and_then(Value::as_f64) else {
            continue;
        };
        let surpassed = w.get("surpassedThreshold").is_some_and(|v| !v.is_null());
        let mut sev = w
            .get("status")
            .and_then(Value::as_str)
            .map(severity_from_str)
            .unwrap_or_default();
        if surpassed && sev == Severity::Normal {
            sev = Severity::Warning;
        }
        windows.push(UsageWindow {
            label: label.into(),
            used_percent: (u * 100.0) as f32,
            resets_at_ms: w.get("resetsAt").and_then(Value::as_i64).map(|s| s * 1000),
            severity: sev,
        });
    }
    if windows.is_empty() {
        return None;
    }
    Some(UsageSnapshot {
        agent: AgentKind::Claude,
        plan: None,
        windows,
        fetched_at_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rfc3339() {
        assert_eq!(parse_rfc3339_ms("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            parse_rfc3339_ms("2026-12-18T20:00:00Z"),
            Some(1797624000000)
        );
        assert_eq!(
            parse_rfc3339_ms("2026-12-18T22:00:00.250+02:00"),
            Some(1797624000250)
        );
        assert_eq!(
            parse_rfc3339_ms("2024-02-29T00:00:00-01:30"),
            Some(1709170200000)
        );
        // Compact offsets without a colon (`+0200`) must not be parsed as 200 hours.
        assert_eq!(
            parse_rfc3339_ms("2026-12-18T22:00:00+0200"),
            Some(1797624000000)
        );
        assert_eq!(parse_rfc3339_ms("garbage"), None);
        assert_eq!(parse_rfc3339_ms("2026-13-01T00:00:00Z"), None);
        assert_eq!(parse_rfc3339_ms("2026-02-30T00:00:00Z"), None);
        assert_eq!(parse_rfc3339_ms("2025-02-29T00:00:00Z"), None);
        assert_eq!(parse_rfc3339_ms("2026-04-31T00:00:00Z"), None);
    }

    #[test]
    fn labels() {
        assert_eq!(limit_label("session", "session", None), "5h");
        assert_eq!(limit_label("weekly_all", "weekly", None), "7d");
        assert_eq!(limit_label("weekly_opus", "weekly", None), "7d · Opus");
        assert_eq!(
            limit_label("x", "weekly", Some("sonnet")),
            "7d · Sonnet"
        );
        assert_ne!(limit_label("session", "session", None), limit_label("weekly_all", "weekly", None));
    }

    #[test]
    fn get_usage() {
        let r = json!({"subscription_type":"pro","rate_limits":{"limits":[
            {"kind":"session","group":"session","percent":43,"percent_precise":43.4,"resets_at":"2026-12-18T20:00:00Z","severity":"normal"},
            {"kind":"weekly_all","group":"weekly","percent":80,"resets_at":"2026-12-19T20:00:00+00:00","severity":"warning"}]}});
        let s = from_get_usage(&r, 5).unwrap();
        assert_eq!(s.plan.as_deref(), Some("pro"));
        assert_eq!(s.windows.len(), 2);
        assert_eq!(s.windows[0].label, "5h");
        assert!((s.windows[0].used_percent - 43.4).abs() < 1e-3);
        assert_eq!(s.windows[0].resets_at_ms, Some(1797624000000));
        assert_eq!(s.windows[1].label, "7d");
        assert_eq!(s.windows[1].severity, Severity::Warning);
        assert!(from_get_usage(&json!({}), 0).is_none());
        assert!(from_get_usage(&json!({"rate_limits":{"limits":[]}}), 0).is_none());
    }

    #[test]
    fn get_usage_fixture() {
        let v: Value =
            serde_json::from_str(include_str!("../../../docs/fixtures/claude-get-usage.json"))
                .unwrap();
        let s = from_get_usage(&v["response"]["response"], 0).unwrap();
        assert_eq!(s.windows.len(), 2);
        assert_eq!(s.windows[0].label, "5h");
        assert_eq!(s.windows[1].label, "7d");
    }

    #[test]
    fn rate_limit_event() {
        let l = include_str!("../../../docs/fixtures/claude-text-turn.jsonl")
            .lines()
            .find(|l| l.contains("rate_limit_event"))
            .unwrap();
        let v: Value = serde_json::from_str(l).unwrap();
        let s = from_rate_limit_info(&v["rate_limit_info"], 0).unwrap();
        assert_eq!(s.windows[0].label, "5h");
        assert_eq!(s.windows[1].label, "7d");
        assert_eq!(s.windows[1].severity, Severity::Warning);
        assert_eq!(s.windows[0].severity, Severity::Normal);
        assert_eq!(s.windows[0].resets_at_ms.unwrap() % 1000, 0);
        let rej = json!({"unifiedWindows":{"five_hour":{"utilization":1.0,"resetsAt":10,"status":"rejected"}}});
        assert_eq!(
            from_rate_limit_info(&rej, 0).unwrap().windows[0].severity,
            Severity::Critical
        );
        assert!(from_rate_limit_info(&json!({}), 0).is_none());
    }
}
