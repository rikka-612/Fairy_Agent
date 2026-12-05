//! Calendar invitations (ICS): read by code, not by a model, since they say exactly
//! when, where and what. Times end up as local "YYYY-MM-DD HH:MM".

use super::parse::{clean_line, CalEvent};
use chrono::{Local, NaiveDate, NaiveDateTime, TimeZone, Utc};

/// Zones with a fixed offset (no daylight saving) that invitations commonly name.
/// IANA zones outside this list use their stored time zone rules.
fn fixed_offset(tzid: &str) -> Option<i32> {
    let t = tzid.trim_matches('"').to_ascii_lowercase();
    if ["utc", "gmt", "etc/utc", "etc/gmt", "z"].contains(&t.as_str()) || t.starts_with("(utc) ") {
        return Some(0);
    }
    const EIGHT: &[&str] = &["asia/shanghai", "asia/chongqing", "asia/hong_kong", "asia/taipei", "asia/singapore", "asia/macau", "china standard time", "taipei standard time", "singapore standard time", "prc"];
    if EIGHT.iter().any(|z| t == *z) || t.contains("beijing") {
        return Some(8 * 3600);
    }
    if ["asia/tokyo", "tokyo standard time", "asia/seoul", "korea standard time"].contains(&t.as_str()) {
        return Some(9 * 3600);
    }
    None
}

/// An ICS date or date-time in local time, with an offset when the clock repeats.
fn local_time(value: &str, tzid: Option<&str>) -> Option<String> {
    let v = value.trim();
    if v.len() == 8 {
        let d = NaiveDate::parse_from_str(v, "%Y%m%d").ok()?;
        return Some(format!("{} 00:00", d.format("%Y-%m-%d")));
    }
    let (body, utc) = match v.strip_suffix('Z') {
        Some(b) => (b, true),
        None => (v, false),
    };
    let naive = NaiveDateTime::parse_from_str(body, "%Y%m%dT%H%M%S").or_else(|_| NaiveDateTime::parse_from_str(body, "%Y%m%dT%H%M")).ok()?;
    let ts = if utc {
        Utc.from_utc_datetime(&naive).timestamp()
    } else if let Some(zone) = tzid {
        named_timestamp(naive, zone)?
    } else {
        Local.from_local_datetime(&naive).single()?.timestamp()
    };
    let local = Local.timestamp_opt(ts, 0).single()?;
    if Local.from_local_datetime(&local.naive_local()).single().is_none() {
        // A fall-back hour can appear twice on the user's clock.
        Some(local.to_rfc3339())
    } else {
        Some(local.format("%Y-%m-%d %H:%M").to_string())
    }
}

fn named_timestamp(naive: NaiveDateTime, zone: &str) -> Option<i64> {
    let zone = zone.trim_matches('"');
    if let Some(offset) = fixed_offset(zone) {
        return Some(naive.and_utc().timestamp() - i64::from(offset));
    }
    // Common Windows identifiers used by Exchange invitations.
    let iana = match zone.to_ascii_lowercase().as_str() {
        "eastern standard time" => "America/New_York",
        "central standard time" => "America/Chicago",
        "mountain standard time" => "America/Denver",
        "pacific standard time" => "America/Los_Angeles",
        "gmt standard time" => "Europe/London",
        "w. europe standard time" => "Europe/Berlin",
        _ => zone,
    };
    let tz = jiff::tz::TimeZone::get(iana).ok()?;
    let civil: jiff::civil::DateTime = naive.format("%Y-%m-%dT%H:%M:%S").to_string().parse().ok()?;
    Some(tz.to_ambiguous_timestamp(civil).unambiguous().ok()?.as_second())
}

fn unescape(v: &str) -> String {
    v.replace("\\n", " ").replace("\\N", " ").replace("\\,", ",").replace("\\;", ";").replace("\\\\", "\\")
}

/// Split "NAME;PARAM=x;PARAM2=y:value" into (NAME, params, value).
fn property(line: &str) -> Option<(String, Vec<(String, String)>, String)> {
    // The value starts at the first ':' outside quotes.
    let mut quote = false;
    let mut split = None;
    for (i, c) in line.char_indices() {
        match c {
            '"' => quote = !quote,
            ':' if !quote => {
                split = Some(i);
                break;
            }
            _ => {}
        }
    }
    let i = split?;
    let mut head = line[..i].split(';');
    let name = head.next()?.trim().to_ascii_uppercase();
    let params = head.filter_map(|p| p.split_once('=').map(|(k, v)| (k.trim().to_ascii_uppercase(), v.trim().to_string()))).collect();
    Some((name, params, line[i + 1..].to_string()))
}

pub fn parse(text: &str) -> Vec<CalEvent> {
    // Unfold: a line starting with a space or tab continues the previous one.
    let mut lines: Vec<String> = Vec::new();
    for raw in text.split('\n') {
        let raw = raw.trim_end_matches('\r');
        if (raw.starts_with(' ') || raw.starts_with('\t')) && !lines.is_empty() {
            lines.last_mut().unwrap().push_str(&raw[1..]);
        } else {
            lines.push(raw.to_string());
        }
    }
    let mut method = String::new();
    let mut out = Vec::new();
    let mut cur: Option<CalEvent> = None;
    let mut depth_other = 0;
    for line in &lines {
        let Some((name, params, value)) = property(line) else { continue };
        let tzid = params.iter().find(|(k, _)| k == "TZID").map(|(_, v)| v.as_str());
        match (name.as_str(), value.trim().to_ascii_uppercase().as_str()) {
            ("BEGIN", "VEVENT") => {
                cur = Some(CalEvent { method: method.clone(), ..Default::default() });
                depth_other = 0;
                continue;
            }
            ("END", "VEVENT") => {
                if let Some(e) = cur.take() {
                    out.push(e);
                }
                continue;
            }
            // Alarms and other nested components inside an event: their DTSTART etc.
            // must not override the event's.
            ("BEGIN", _) if cur.is_some() => {
                depth_other += 1;
                continue;
            }
            ("END", _) if cur.is_some() => {
                depth_other -= 1;
                continue;
            }
            ("METHOD", m) if cur.is_none() => method = m.to_string(),
            _ => {}
        }
        let Some(e) = cur.as_mut().filter(|_| depth_other == 0) else { continue };
        match name.as_str() {
            "UID" => e.uid = clean_line(&value, 200),
            "SUMMARY" => e.summary = clean_line(&unescape(&value), 60),
            "LOCATION" => e.location = clean_line(&unescape(&value), 60),
            "DTSTART" => e.start = local_time(&value, tzid).unwrap_or_default(),
            "DTEND" => e.end = local_time(&value, tzid).unwrap_or_default(),
            "SEQUENCE" => e.sequence = value.trim().parse().unwrap_or(0),
            "ORGANIZER" => {
                let v = value.trim();
                e.organizer = v.strip_prefix("mailto:").or_else(|| v.strip_prefix("MAILTO:")).unwrap_or(v).trim().to_ascii_lowercase();
            }
            "STATUS" if value.trim().eq_ignore_ascii_case("CANCELLED") => e.method = "CANCEL".into(),
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_zones_apply_dst_and_reject_unresolved_times() {
        let time = |input: &str| NaiveDateTime::parse_from_str(input, "%Y-%m-%d %H:%M").unwrap();
        let winter = time("2026-01-12 09:00");
        let summer = time("2026-07-12 09:00");
        let zone = "America/New_York";
        assert_eq!(named_timestamp(winter, zone), Some(winter.and_utc().timestamp() + 5 * 3600));
        assert_eq!(named_timestamp(summer, zone), Some(summer.and_utc().timestamp() + 4 * 3600));
        assert_eq!(named_timestamp(summer, "Eastern Standard Time"), named_timestamp(summer, zone));
        assert_eq!(named_timestamp(time("2026-03-08 02:30"), zone), None);
        assert_eq!(named_timestamp(time("2026-11-01 01:30"), zone), None);
        assert_eq!(named_timestamp(summer, "Unresolved/Custom"), None);

        let events = parse("BEGIN:VEVENT\nUID:example\nDTSTART;TZID=Unresolved/Custom:20260712T090000\nEND:VEVENT");
        assert_eq!(events.len(), 1);
        assert!(events[0].start.is_empty());
    }

    #[test]
    fn an_invitation_is_read() {
        let ics = "BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nBEGIN:VTIMEZONE\r\nTZID:China Standard Time\r\nBEGIN:STANDARD\r\nDTSTART:16010101T000000\r\nEND:STANDARD\r\nEND:VTIMEZONE\r\n\
BEGIN:VEVENT\r\nUID:abc-123\r\nSEQUENCE:2\r\nSUMMARY:课题组\\, 周会\r\nLOCATION:A301\r\nORGANIZER;CN=张三:mailto:ZS@lab.edu.cn\r\n\
DTSTART;TZID=China Standard Time:20261210T140000\r\nDTEND;TZID=China Standard Time:20261210T15\r\n 0000\r\n\
BEGIN:VALARM\r\nTRIGGER:-PT15M\r\nDTSTART:19990101T000000Z\r\nEND:VALARM\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let ev = parse(ics);
        assert_eq!(ev.len(), 1);
        let e = &ev[0];
        assert_eq!((e.uid.as_str(), e.method.as_str(), e.sequence), ("abc-123", "REQUEST", 2));
        assert_eq!(e.summary, "课题组, 周会");
        assert_eq!(e.organizer, "zs@lab.edu.cn");
        let expect = |s: &str| {
            let n = NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M").unwrap();
            let ts = n.and_utc().timestamp() - 8 * 3600;
            Local.timestamp_opt(ts, 0).unwrap().format("%Y-%m-%d %H:%M").to_string()
        };
        assert_eq!(e.start, expect("2026-12-10 14:00"));
        assert_eq!(e.end, expect("2026-12-10 15:00"));
    }

    #[test]
    fn a_cancellation_is_marked() {
        let ics = "BEGIN:VCALENDAR\nMETHOD:CANCEL\nBEGIN:VEVENT\nUID:u1\nDTSTART:20261210T060000Z\nEND:VEVENT\nEND:VCALENDAR\n";
        assert_eq!(parse(ics)[0].method, "CANCEL");
    }
}
