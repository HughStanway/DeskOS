use std::collections::{HashMap, HashSet};

use chrono::{
    DateTime, Datelike, Duration, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Utc, Weekday,
};
use chrono_tz::Tz;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalendarEvent {
    pub uid: String,
    pub summary: String,
    pub calendar_name: String,
    pub start: DateTime<Tz>,
    pub end: DateTime<Tz>,
    pub all_day: bool,
}

#[derive(Debug, Clone)]
enum IcalTime {
    Date(NaiveDate),
    DateTimeUtc(DateTime<Utc>),
    DateTimeZoned(NaiveDateTime, Tz),
    DateTimeFloating(NaiveDateTime),
}

impl IcalTime {
    fn to_local_dt(&self, display_tz: Tz) -> Option<DateTime<Tz>> {
        match *self {
            IcalTime::Date(d) => local_midnight(d, display_tz),
            IcalTime::DateTimeUtc(dt) => Some(dt.with_timezone(&display_tz)),
            IcalTime::DateTimeZoned(naive, tz) => {
                resolve_local_naive(naive, tz).map(|dt| dt.with_timezone(&display_tz))
            }
            IcalTime::DateTimeFloating(naive) => resolve_local_naive(naive, display_tz),
        }
    }

    fn is_date_only(&self) -> bool {
        matches!(self, IcalTime::Date(_))
    }

    fn source_tz(&self, display_tz: Tz) -> Tz {
        match *self {
            IcalTime::DateTimeZoned(_, tz) => tz,
            _ => display_tz,
        }
    }
}

#[derive(Debug, Default)]
struct RawVEvent {
    uid: Option<String>,
    summary: Option<String>,
    status: Option<String>,
    dtstart: Option<IcalTime>,
    dtend: Option<IcalTime>,
    duration: Option<Duration>,
    rrule: Option<String>,
    recurrence_id: Option<IcalTime>,
    exdates: Vec<IcalTime>,
}

/// Parses a single `VCALENDAR` payload and returns upcoming/active events within
/// `[now_local, window_end]` sorted chronologically.
pub fn parse_ical_events(
    ics: &str,
    calendar_name: &str,
    now_local: DateTime<Tz>,
    window_end: DateTime<Tz>,
    display_tz: Tz,
) -> Vec<CalendarEvent> {
    let lines = unfold_lines(ics);
    let raw_events = extract_vevents(&lines);

    // Track overridden or cancelled recurrence instances by (UID, start timestamp).
    let mut overridden: HashMap<String, HashSet<i64>> = HashMap::new();
    for ev in &raw_events {
        if let (Some(uid), Some(rec_id)) = (&ev.uid, &ev.recurrence_id) {
            if let Some(dt) = rec_id.to_local_dt(display_tz) {
                overridden.entry(uid.clone()).or_default().insert(dt.timestamp());
            }
        }
    }

    let mut out = Vec::new();
    let today = now_local.date_naive();

    for ev in raw_events {
        if ev
            .status
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case("CANCELLED"))
        {
            continue;
        }

        let Some(dtstart) = ev.dtstart else {
            continue;
        };
        let Some(start_dt) = dtstart.to_local_dt(display_tz) else {
            continue;
        };

        let all_day = dtstart.is_date_only();
        let duration = compute_event_duration(&dtstart, ev.dtend.as_ref(), ev.duration, display_tz);
        let summary = ev
            .summary
            .map(|s| unescape_ical_text(&s))
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "(Untitled)".to_string());
        let uid = ev.uid.unwrap_or_else(|| format!("{summary}@{}", start_dt.timestamp()));

        let mut excluded_ts: HashSet<i64> = ev
            .exdates
            .iter()
            .filter_map(|t| t.to_local_dt(display_tz))
            .map(|dt| dt.timestamp())
            .collect();

        // Only skip overridden timestamps on the master recurring event, not on override instances.
        if ev.recurrence_id.is_none() {
            if let Some(ov) = overridden.get(&uid) {
                excluded_ts.extend(ov.iter().copied());
            }
        }

        let instances = if let Some(rrule_str) = &ev.rrule {
            expand_rrule(&dtstart, rrule_str, window_end, display_tz)
        } else {
            vec![start_dt]
        };

        for inst_start in instances {
            if excluded_ts.contains(&inst_start.timestamp()) {
                continue;
            }
            let inst_end = inst_start + duration;

            let is_relevant = if all_day {
                // Keep all-day events ending after today's start and starting before window_end.
                let end_date = (inst_end - Duration::seconds(1)).date_naive();
                end_date >= today && inst_start < window_end
            } else {
                inst_end > now_local && inst_start < window_end
            };

            if is_relevant {
                out.push(CalendarEvent {
                    uid: uid.clone(),
                    summary: summary.clone(),
                    calendar_name: calendar_name.to_string(),
                    start: inst_start,
                    end: inst_end,
                    all_day,
                });
            }
        }
    }

    out
}

fn unfold_lines(input: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for raw in input.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if (line.starts_with(' ') || line.starts_with('\t')) && !lines.is_empty() {
            if let Some(last) = lines.last_mut() {
                last.push_str(&line[1..]);
            }
        } else {
            lines.push(line.to_string());
        }
    }
    lines
}

fn extract_vevents(lines: &[String]) -> Vec<RawVEvent> {
    let mut events = Vec::new();
    let mut current: Option<RawVEvent> = None;
    let mut in_valarm = false;

    for line in lines {
        let trimmed = line.trim();
        if trimmed.eq_ignore_ascii_case("BEGIN:VEVENT") {
            current = Some(RawVEvent::default());
            in_valarm = false;
            continue;
        }
        if trimmed.eq_ignore_ascii_case("END:VEVENT") {
            if let Some(ev) = current.take() {
                events.push(ev);
            }
            in_valarm = false;
            continue;
        }
        if trimmed.eq_ignore_ascii_case("BEGIN:VALARM") {
            in_valarm = true;
            continue;
        }
        if trimmed.eq_ignore_ascii_case("END:VALARM") {
            in_valarm = false;
            continue;
        }

        if in_valarm {
            continue;
        }

        let Some(ev) = current.as_mut() else {
            continue;
        };

        let Some((name_and_params, value)) = line.split_once(':') else {
            continue;
        };

        let mut parts = name_and_params.split(';');
        let prop_name = parts.next().unwrap_or("").trim().to_ascii_uppercase();
        let params: Vec<(&str, &str)> = parts
            .filter_map(|p| {
                let (k, v) = p.split_once('=')?;
                Some((k.trim(), v.trim().trim_matches('"')))
            })
            .collect();

        match prop_name.as_str() {
            "UID" => ev.uid = Some(value.trim().to_string()),
            "SUMMARY" => ev.summary = Some(value.to_string()),
            "STATUS" => ev.status = Some(value.trim().to_string()),
            "DTSTART" => ev.dtstart = parse_ical_time(value.trim(), &params),
            "DTEND" => ev.dtend = parse_ical_time(value.trim(), &params),
            "DURATION" => ev.duration = parse_ical_duration(value.trim()),
            "RRULE" => ev.rrule = Some(value.trim().to_string()),
            "RECURRENCE-ID" => ev.recurrence_id = parse_ical_time(value.trim(), &params),
            "EXDATE" => {
                for item in value.split(',') {
                    if let Some(t) = parse_ical_time(item.trim(), &params) {
                        ev.exdates.push(t);
                    }
                }
            }
            _ => {}
        }
    }

    events
}

fn parse_ical_time(value: &str, params: &[(&str, &str)]) -> Option<IcalTime> {
    let value_type = params
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("VALUE"))
        .map(|(_, v)| *v);
    let tzid = params
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("TZID"))
        .map(|(_, v)| *v);

    if value_type.is_some_and(|v| v.eq_ignore_ascii_case("DATE")) || value.len() == 8 {
        let d = NaiveDate::parse_from_str(value, "%Y%m%d").ok()?;
        return Some(IcalTime::Date(d));
    }

    if let Some(stripped) = value.strip_suffix('Z') {
        let naive = NaiveDateTime::parse_from_str(stripped, "%Y%m%dT%H%M%S").ok()?;
        return Some(IcalTime::DateTimeUtc(Utc.from_utc_datetime(&naive)));
    }

    let naive = NaiveDateTime::parse_from_str(value, "%Y%m%dT%H%M%S").ok()?;
    if let Some(tz_name) = tzid {
        if let Ok(tz) = tz_name.parse::<Tz>() {
            return Some(IcalTime::DateTimeZoned(naive, tz));
        }
    }
    Some(IcalTime::DateTimeFloating(naive))
}

fn parse_ical_duration(raw: &str) -> Option<Duration> {
    let s = raw.trim();
    let (neg, rest) = if let Some(r) = s.strip_prefix('-') {
        (true, r)
    } else if let Some(r) = s.strip_prefix('+') {
        (false, r)
    } else {
        (false, s)
    };
    let rest = rest.strip_prefix('P')?;

    let mut total_secs: i64 = 0;
    let mut num_buf = String::new();
    let mut in_time = false;

    for ch in rest.chars() {
        if ch == 'T' {
            in_time = true;
            continue;
        }
        if ch.is_ascii_digit() {
            num_buf.push(ch);
            continue;
        }
        let n: i64 = num_buf.parse().ok()?;
        num_buf.clear();
        match (in_time, ch) {
            (false, 'W') => total_secs += n * 7 * 86_400,
            (false, 'D') => total_secs += n * 86_400,
            (true, 'H') => total_secs += n * 3_600,
            (true, 'M') => total_secs += n * 60,
            (true, 'S') => total_secs += n,
            _ => return None,
        }
    }

    Some(Duration::seconds(if neg { -total_secs } else { total_secs }))
}

fn compute_event_duration(
    dtstart: &IcalTime,
    dtend: Option<&IcalTime>,
    duration: Option<Duration>,
    display_tz: Tz,
) -> Duration {
    if let Some(end) = dtend {
        if let (Some(s), Some(e)) = (dtstart.to_local_dt(display_tz), end.to_local_dt(display_tz)) {
            let diff = e - s;
            if diff > Duration::zero() {
                return diff;
            }
        }
    }
    if let Some(dur) = duration {
        if dur > Duration::zero() {
            return dur;
        }
    }
    if dtstart.is_date_only() {
        Duration::days(1)
    } else {
        Duration::hours(1)
    }
}

fn expand_rrule(
    dtstart: &IcalTime,
    rrule: &str,
    window_end: DateTime<Tz>,
    display_tz: Tz,
) -> Vec<DateTime<Tz>> {
    let mut freq: Option<&str> = None;
    let mut interval: u32 = 1;
    let mut count: Option<usize> = None;
    let mut until: Option<DateTime<Tz>> = None;
    let mut byday: Vec<Weekday> = Vec::new();

    for part in rrule.split(';') {
        let Some((k, v)) = part.split_once('=') else {
            continue;
        };
        match k.trim().to_ascii_uppercase().as_str() {
            "FREQ" => freq = Some(v.trim()),
            "INTERVAL" => {
                if let Ok(n) = v.trim().parse::<u32>() {
                    if n > 0 {
                        interval = n;
                    }
                }
            }
            "COUNT" => {
                count = v.trim().parse::<usize>().ok();
            }
            "UNTIL" => {
                if let Some(t) = parse_ical_time(v.trim(), &[]) {
                    until = t.to_local_dt(display_tz).map(|dt| {
                        if t.is_date_only() {
                            dt + Duration::days(1) - Duration::seconds(1)
                        } else {
                            dt
                        }
                    });
                }
            }
            "BYDAY" => {
                for item in v.split(',') {
                    let code = item.trim();
                    let suffix = if code.len() >= 2 {
                        &code[code.len() - 2..]
                    } else {
                        code
                    };
                    if let Some(wd) = parse_ical_weekday(suffix) {
                        byday.push(wd);
                    }
                }
            }
            _ => {}
        }
    }

    let Some(freq) = freq else {
        return dtstart.to_local_dt(display_tz).into_iter().collect();
    };

    let limit_end = match until {
        Some(u) if u < window_end => u,
        _ => window_end,
    };

    let src_tz = dtstart.source_tz(display_tz);
    let (base_date, base_time) = match *dtstart {
        IcalTime::Date(d) => (d, NaiveTime::from_hms_opt(0, 0, 0).unwrap()),
        IcalTime::DateTimeUtc(u) => {
            let local = u.with_timezone(&src_tz);
            (local.date_naive(), local.time())
        }
        IcalTime::DateTimeZoned(n, _) | IcalTime::DateTimeFloating(n) => (n.date(), n.time()),
    };

    let mut instances = Vec::new();
    let max_emitted = count.unwrap_or(4_000).min(4_000);
    let mut emitted = 0usize;

    match freq.to_ascii_uppercase().as_str() {
        "DAILY" => {
            let mut d = base_date;
            while emitted < max_emitted {
                let Some(dt) = combine_to_display(d, base_time, dtstart.is_date_only(), src_tz, display_tz) else {
                    break;
                };
                if dt > limit_end {
                    break;
                }
                instances.push(dt);
                emitted += 1;
                d += Duration::days(i64::from(interval));
            }
        }
        "WEEKLY" => {
            let mut target_days = if byday.is_empty() {
                vec![base_date.weekday()]
            } else {
                byday
            };
            target_days.sort_by_key(|wd| wd.num_days_from_monday());
            target_days.dedup();

            // Start of the week (Monday) containing base_date.
            let mut week_monday =
                base_date - Duration::days(i64::from(base_date.weekday().num_days_from_monday()));

            'outer: while emitted < max_emitted {
                for &wd in &target_days {
                    let cand_date = week_monday + Duration::days(i64::from(wd.num_days_from_monday()));
                    if cand_date < base_date {
                        continue;
                    }
                    let Some(dt) = combine_to_display(cand_date, base_time, dtstart.is_date_only(), src_tz, display_tz) else {
                        continue;
                    };
                    if dt > limit_end {
                        break 'outer;
                    }
                    instances.push(dt);
                    emitted += 1;
                    if emitted >= max_emitted {
                        break 'outer;
                    }
                }
                week_monday += Duration::weeks(i64::from(interval));
            }
        }
        "MONTHLY" => {
            let mut step = 0u32;
            while emitted < max_emitted {
                let total_months = (base_date.year() * 12 + (base_date.month0() as i32))
                    + (step as i32) * (interval as i32);
                let year = total_months.div_euclid(12);
                let month = (total_months.rem_euclid(12) + 1) as u32;
                if let Some(d) = NaiveDate::from_ymd_opt(year, month, base_date.day()) {
                    if let Some(dt) = combine_to_display(d, base_time, dtstart.is_date_only(), src_tz, display_tz) {
                        if dt > limit_end {
                            break;
                        }
                        instances.push(dt);
                        emitted += 1;
                    }
                }
                step += 1;
                if step > 2_000 {
                    break;
                }
            }
        }
        "YEARLY" => {
            let mut step = 0u32;
            while emitted < max_emitted {
                let year = base_date.year() + (step as i32) * (interval as i32);
                if let Some(d) = NaiveDate::from_ymd_opt(year, base_date.month(), base_date.day()) {
                    if let Some(dt) = combine_to_display(d, base_time, dtstart.is_date_only(), src_tz, display_tz) {
                        if dt > limit_end {
                            break;
                        }
                        instances.push(dt);
                        emitted += 1;
                    }
                }
                step += 1;
                if step > 200 {
                    break;
                }
            }
        }
        _ => {
            if let Some(dt) = dtstart.to_local_dt(display_tz) {
                instances.push(dt);
            }
        }
    }

    instances
}

fn combine_to_display(
    date: NaiveDate,
    time: NaiveTime,
    is_date_only: bool,
    src_tz: Tz,
    display_tz: Tz,
) -> Option<DateTime<Tz>> {
    if is_date_only {
        local_midnight(date, display_tz)
    } else {
        let naive = NaiveDateTime::new(date, time);
        resolve_local_naive(naive, src_tz).map(|dt| dt.with_timezone(&display_tz))
    }
}

fn local_midnight(date: NaiveDate, tz: Tz) -> Option<DateTime<Tz>> {
    let naive = date.and_hms_opt(0, 0, 0)?;
    resolve_local_naive(naive, tz)
}

fn resolve_local_naive(naive: NaiveDateTime, tz: Tz) -> Option<DateTime<Tz>> {
    tz.from_local_datetime(&naive)
        .earliest()
        .or_else(|| tz.from_local_datetime(&(naive + Duration::hours(1))).earliest())
}

fn parse_ical_weekday(code: &str) -> Option<Weekday> {
    match code.to_ascii_uppercase().as_str() {
        "MO" => Some(Weekday::Mon),
        "TU" => Some(Weekday::Tue),
        "WE" => Some(Weekday::Wed),
        "TH" => Some(Weekday::Thu),
        "FR" => Some(Weekday::Fri),
        "SA" => Some(Weekday::Sat),
        "SU" => Some(Weekday::Sun),
        _ => None,
    }
}

fn unescape_ical_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') | Some('N') => out.push(' '),
                Some(',') => out.push(','),
                Some(';') => out.push(';'),
                Some('\\') => out.push('\\'),
                Some(other) => out.push(other),
                None => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_timed_all_day_and_recurring_events_with_exdate() {
        let ics = "BEGIN:VCALENDAR\r\n\
VERSION:2.0\r\n\
BEGIN:VEVENT\r\n\
UID:standup-1\r\n\
SUMMARY:Daily standup\\, team\r\n\
DTSTART;TZID=Europe/London:20261224T093000\r\n\
DTEND;TZID=Europe/London:20261224T100000\r\n\
RRULE:FREQ=DAILY;COUNT=4\r\n\
EXDATE;TZID=Europe/London:20261225T093000\r\n\
END:VEVENT\r\n\
BEGIN:VEVENT\r\n\
UID:holiday-1\r\n\
SUMMARY:Christmas Day\r\n\
DTSTART;VALUE=DATE:20261225\r\n\
DTEND;VALUE=DATE:20261226\r\n\
END:VEVENT\r\n\
BEGIN:VEVENT\r\n\
UID:cancelled-1\r\n\
SUMMARY:Cancelled meeting\r\n\
STATUS:CANCELLED\r\n\
DTSTART;TZID=Europe/London:20261224T150000\r\n\
DTEND;TZID=Europe/London:20261224T160000\r\n\
END:VEVENT\r\n\
END:VCALENDAR\r\n";

        let tz: Tz = "Europe/London".parse().unwrap();
        let now = tz.with_ymd_and_hms(2026, 12, 24, 9, 0, 0).unwrap();
        let window_end = now + Duration::days(5);

        let mut events = parse_ical_events(ics, "Personal", now, window_end, tz);
        events.sort_by_key(|e| e.start);

        // Standup on Dec 24, skipped Dec 25 (EXDATE), occurs Dec 26 & 27 -> 3 standups + Christmas Day = 4 events.
        assert_eq!(events.len(), 4);
        assert_eq!(events[0].summary, "Daily standup, team");
        assert_eq!(events[0].start.day(), 24);
        assert!(!events[0].all_day);

        assert_eq!(events[1].summary, "Christmas Day");
        assert_eq!(events[1].start.day(), 25);
        assert!(events[1].all_day);

        assert_eq!(events[2].start.day(), 26);
        assert_eq!(events[3].start.day(), 27);
    }

    #[test]
    fn unfolds_folded_summary_and_ignores_valarm_properties() {
        let ics = concat!(
            "BEGIN:VCALENDAR\r\n",
            "BEGIN:VEVENT\r\n",
            "UID:folded-1\r\n",
            "SUMMARY:Quarterly planning \r\n",
            " with design team\r\n",
            "DTSTART:20261224T140000Z\r\n",
            "DURATION:PT45M\r\n",
            "BEGIN:VALARM\r\n",
            "ACTION:DISPLAY\r\n",
            "SUMMARY:Alarm reminder should be ignored\r\n",
            "END:VALARM\r\n",
            "END:VEVENT\r\n",
            "END:VCALENDAR\r\n",
        );

        let tz: Tz = "Europe/London".parse().unwrap();
        let now = tz.with_ymd_and_hms(2026, 12, 24, 12, 0, 0).unwrap();
        let events = parse_ical_events(ics, "Work", now, now + Duration::days(2), tz);

        assert_eq!(events.len(), 1);
        assert_eq!(events[0].summary, "Quarterly planning with design team");
        assert_eq!(events[0].end - events[0].start, Duration::minutes(45));
    }
}
