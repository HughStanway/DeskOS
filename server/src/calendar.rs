use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use reqwest::Method;
use tokio::sync::{watch, RwLock};
use tracing::{debug, info, warn};
use url::Url;

use crate::config::{CalDavAccount, Config};
use crate::ical::{parse_ical_events, CalendarEvent};

#[derive(Debug, Clone)]
pub struct CalendarSnapshot {
    pub events: Vec<CalendarEvent>,
    pub updated_at: DateTime<Utc>,
}

pub type SharedCalendar = Arc<RwLock<Option<CalendarSnapshot>>>;

#[derive(Debug, Clone)]
struct DiscoveredCalendar {
    url: Url,
    name: String,
}

const PROPFIND_PRINCIPAL_BODY: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:">
  <d:prop>
    <d:current-user-principal/>
  </d:prop>
</d:propfind>"#;

const PROPFIND_HOME_BODY: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">
  <d:prop>
    <c:calendar-home-set/>
  </d:prop>
</d:propfind>"#;

const PROPFIND_CALENDARS_BODY: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">
  <d:prop>
    <d:resourcetype/>
    <d:displayname/>
    <c:supported-calendar-component-set/>
  </d:prop>
</d:propfind>"#;

pub fn spawn_calendar_poller(config: Config, store: SharedCalendar, notify: watch::Sender<u64>) {
    if config.calendars.is_empty() {
        info!("calendar poller disabled; no CalDAV accounts configured");
        return;
    }

    tokio::spawn(async move {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .user_agent("DeskOS/0.3")
            .build()
            .expect("failed to build CalDAV HTTP client");

        info!(
            accounts = config.calendars.len(),
            poll_secs = config.calendar_poll_secs,
            lookahead_days = config.calendar_lookahead_days,
            "calendar poller started"
        );

        let mut ticker = tokio::time::interval(Duration::from_secs(config.calendar_poll_secs));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        loop {
            ticker.tick().await;
            let started = Instant::now();
            match fetch_all_accounts(&client, &config).await {
                Ok((snapshot, accounts_ok, accounts_failed)) => {
                    let duration_ms = started.elapsed().as_millis() as u64;
                    let updated_local = snapshot.updated_at.with_timezone(&config.timezone);
                    let next_event = snapshot.events.first().map(|ev| {
                        if ev.all_day {
                            format!("{} (all day)", ev.summary)
                        } else {
                            format!("{} @ {}", ev.summary, ev.start.format("%a %H:%M"))
                        }
                    });
                    info!(
                        duration_ms,
                        updated_at = %updated_local.format("%H:%M:%S"),
                        total_events = snapshot.events.len(),
                        accounts_ok,
                        accounts_failed,
                        next_event = next_event.as_deref().unwrap_or("none"),
                        "calendar updated"
                    );
                    *store.write().await = Some(snapshot);
                    notify.send_modify(|rev| *rev = rev.wrapping_add(1));
                }
                Err(err) => {
                    let duration_ms = started.elapsed().as_millis() as u64;
                    let has_cached = store.read().await.is_some();
                    warn!(
                        duration_ms,
                        has_cached,
                        error = %err,
                        "calendar sync failed; retaining cached snapshot"
                    );
                }
            }
        }
    });
}

async fn fetch_all_accounts(
    client: &reqwest::Client,
    config: &Config,
) -> Result<(CalendarSnapshot, usize, usize), String> {
    let now_utc = Utc::now();
    let now_local = now_utc.with_timezone(&config.timezone);
    let window_end = now_local + chrono::Duration::days(i64::from(config.calendar_lookahead_days));

    let mut all_events = Vec::new();
    let mut accounts_ok = 0usize;
    let mut accounts_failed = 0usize;
    let mut last_err = None;

    for account in &config.calendars {
        let acct_started = Instant::now();
        match fetch_account_events(client, account, now_local, window_end, config.timezone).await {
            Ok((mut events, cal_count)) => {
                let duration_ms = acct_started.elapsed().as_millis() as u64;
                info!(
                    account = %account.name,
                    calendars = cal_count,
                    events = events.len(),
                    duration_ms,
                    "synced CalDAV account"
                );
                accounts_ok += 1;
                all_events.append(&mut events);
            }
            Err(err) => {
                let duration_ms = acct_started.elapsed().as_millis() as u64;
                warn!(
                    account = %account.name,
                    duration_ms,
                    error = %err,
                    "CalDAV account sync failed"
                );
                accounts_failed += 1;
                last_err = Some(err);
            }
        }
    }

    if accounts_ok == 0 {
        return Err(last_err.unwrap_or_else(|| "no CalDAV accounts succeeded".to_string()));
    }

    // Sort chronologically (all-day events first within the same day) and deduplicate.
    all_events.sort_by(|a, b| {
        a.start
            .cmp(&b.start)
            .then_with(|| b.all_day.cmp(&a.all_day))
            .then_with(|| a.summary.cmp(&b.summary))
    });

    let mut seen: HashSet<(String, i64)> = HashSet::new();
    all_events.retain(|ev| seen.insert((ev.uid.clone(), ev.start.timestamp())));

    Ok((
        CalendarSnapshot {
            events: all_events,
            updated_at: now_utc,
        },
        accounts_ok,
        accounts_failed,
    ))
}

async fn fetch_account_events(
    client: &reqwest::Client,
    account: &CalDavAccount,
    now_local: DateTime<chrono_tz::Tz>,
    window_end: DateTime<chrono_tz::Tz>,
    tz: chrono_tz::Tz,
) -> Result<(Vec<CalendarEvent>, usize), String> {
    let root_url = Url::parse(&account.url)
        .map_err(|e| format!("invalid CalDAV URL '{}': {e}", account.url))?;

    // Step 1: Discover current-user-principal
    debug!(account = %account.name, url = %root_url, "discovering CalDAV principal");
    let principal_xml = dav_request(
        client,
        "PROPFIND",
        &root_url,
        account,
        "0",
        PROPFIND_PRINCIPAL_BODY,
    )
    .await?;
    let principal_href = extract_first_nested_href(&principal_xml, "current-user-principal")
        .ok_or_else(|| "CalDAV discovery failed: missing current-user-principal href".to_string())?;
    let principal_url = root_url
        .join(&principal_href)
        .map_err(|e| format!("failed to resolve principal URL '{principal_href}': {e}"))?;
    debug!(account = %account.name, principal_url = %principal_url, "discovered principal");

    // Step 2: Discover calendar-home-set (note: iCloud returns a partitioned host URL here)
    let home_xml = dav_request(
        client,
        "PROPFIND",
        &principal_url,
        account,
        "0",
        PROPFIND_HOME_BODY,
    )
    .await?;
    let home_href = extract_first_nested_href(&home_xml, "calendar-home-set")
        .ok_or_else(|| "CalDAV discovery failed: missing calendar-home-set href".to_string())?;
    let home_url = principal_url
        .join(&home_href)
        .map_err(|e| format!("failed to resolve calendar-home-set URL '{home_href}': {e}"))?;
    debug!(account = %account.name, home_url = %home_url, "discovered calendar home set");

    // Step 3: List calendar collections under calendar-home-set
    let list_xml = dav_request(
        client,
        "PROPFIND",
        &home_url,
        account,
        "1",
        PROPFIND_CALENDARS_BODY,
    )
    .await?;
    let discovered = parse_calendar_list(&list_xml, &home_url, &account.include)?;
    let cal_names: Vec<&str> = discovered.iter().map(|c| c.name.as_str()).collect();
    info!(
        account = %account.name,
        matched_calendars = discovered.len(),
        calendars = ?cal_names,
        include_filter = ?account.include,
        "discovered CalDAV calendars"
    );

    // Step 4: Query VEVENTs in the active time window for each matched calendar
    // Start the server-side filter 24h earlier so multi-day/all-day events spanning today are captured.
    let query_start_utc = (now_local - chrono::Duration::days(1)).with_timezone(&Utc);
    let query_end_utc = (window_end + chrono::Duration::days(1)).with_timezone(&Utc);
    let report_body = build_calendar_query_xml(query_start_utc, query_end_utc);

    let mut events = Vec::new();
    let cal_count = discovered.len();
    for cal in discovered {
        let cal_started = Instant::now();
        let report_xml =
            dav_request(client, "REPORT", &cal.url, account, "1", &report_body).await?;
        let ics_payloads = extract_calendar_data(&report_xml)?;
        let ics_count = ics_payloads.len();
        let mut cal_events = 0usize;
        for ics in ics_payloads {
            let parsed = parse_ical_events(&ics, &cal.name, now_local, window_end, tz);
            cal_events += parsed.len();
            events.extend(parsed);
        }
        debug!(
            account = %account.name,
            calendar = %cal.name,
            ics_objects = ics_count,
            upcoming_events = cal_events,
            duration_ms = cal_started.elapsed().as_millis() as u64,
            "queried CalDAV calendar"
        );
    }

    Ok((events, cal_count))
}

async fn dav_request(
    client: &reqwest::Client,
    method_str: &str,
    url: &Url,
    account: &CalDavAccount,
    depth: &str,
    body: &str,
) -> Result<String, String> {
    let method = Method::from_bytes(method_str.as_bytes())
        .map_err(|e| format!("invalid HTTP method '{method_str}': {e}"))?;

    let response = client
        .request(method, url.clone())
        .basic_auth(&account.username, Some(&account.password))
        .header("Depth", depth)
        .header("Content-Type", "application/xml; charset=utf-8")
        .body(body.to_string())
        .send()
        .await
        .map_err(|e| format!("{method_str} {url} failed: {e}"))?;

    let status = response.status();
    if !status.is_success() {
        return Err(format!("{method_str} {url} returned HTTP {status}"));
    }

    response
        .text()
        .await
        .map_err(|e| format!("failed to read {method_str} response body: {e}"))
}

fn build_calendar_query_xml(start_utc: DateTime<Utc>, end_utc: DateTime<Utc>) -> String {
    let start_s = start_utc.format("%Y%m%dT%H%M%SZ");
    let end_s = end_utc.format("%Y%m%dT%H%M%SZ");
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<c:calendar-query xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">
  <d:prop>
    <d:getetag/>
    <c:calendar-data/>
  </d:prop>
  <c:filter>
    <c:comp-filter name="VCALENDAR">
      <c:comp-filter name="VEVENT">
        <c:time-range start="{start_s}" end="{end_s}"/>
      </c:comp-filter>
    </c:comp-filter>
  </c:filter>
</c:calendar-query>"#
    )
}

fn extract_first_nested_href(xml: &str, container_local_name: &str) -> Option<String> {
    let doc = roxmltree::Document::parse(xml).ok()?;
    for node in doc.descendants() {
        if node.is_element() && node.tag_name().name() == container_local_name {
            for child in node.descendants() {
                if child.is_element() && child.tag_name().name() == "href" {
                    if let Some(text) = child.text() {
                        let trimmed = text.trim();
                        if !trimmed.is_empty() {
                            return Some(trimmed.to_string());
                        }
                    }
                }
            }
        }
    }
    None
}

fn parse_calendar_list(
    xml: &str,
    base_url: &Url,
    include_filter: &[String],
) -> Result<Vec<DiscoveredCalendar>, String> {
    let doc = roxmltree::Document::parse(xml)
        .map_err(|e| format!("failed to parse CalDAV calendar list XML: {e}"))?;

    let mut calendars = Vec::new();
    for resp in doc
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "response")
    {
        let href = resp
            .children()
            .find(|n| n.is_element() && n.tag_name().name() == "href")
            .and_then(|n| n.text())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let Some(href) = href else {
            continue;
        };

        // Must have <resourcetype> containing <calendar/> (skips inbox/outbox/home itself).
        let is_calendar = resp
            .descendants()
            .find(|n| n.is_element() && n.tag_name().name() == "resourcetype")
            .is_some_and(|rt| {
                rt.descendants()
                    .any(|n| n.is_element() && n.tag_name().name() == "calendar")
            });
        if !is_calendar {
            continue;
        }

        // If supported-calendar-component-set is present, require VEVENT (skip VTODO-only reminder lists).
        if let Some(comp_set) = resp
            .descendants()
            .find(|n| n.is_element() && n.tag_name().name() == "supported-calendar-component-set")
        {
            let supports_vevent = comp_set.descendants().any(|n| {
                n.is_element()
                    && n.tag_name().name() == "comp"
                    && n.attribute("name")
                        .is_some_and(|v| v.eq_ignore_ascii_case("VEVENT"))
            });
            if !supports_vevent {
                continue;
            }
        }

        let display_name = resp
            .descendants()
            .find(|n| n.is_element() && n.tag_name().name() == "displayname")
            .and_then(|n| n.text())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Calendar")
            .to_string();

        if !include_filter.is_empty()
            && !include_filter
                .iter()
                .any(|allowed| allowed.eq_ignore_ascii_case(&display_name))
        {
            continue;
        }

        if let Ok(url) = base_url.join(href) {
            calendars.push(DiscoveredCalendar {
                url,
                name: display_name,
            });
        }
    }

    Ok(calendars)
}

fn extract_calendar_data(xml: &str) -> Result<Vec<String>, String> {
    let doc = roxmltree::Document::parse(xml)
        .map_err(|e| format!("failed to parse CalDAV REPORT XML: {e}"))?;

    let mut payloads = Vec::new();
    for node in doc.descendants() {
        if node.is_element() && node.tag_name().name() == "calendar-data" {
            let mut text = String::new();
            for child in node.children() {
                if let Some(t) = child.text() {
                    text.push_str(t);
                }
            }
            if !text.trim().is_empty() {
                payloads.push(text);
            }
        }
    }
    Ok(payloads)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_icloud_principal_and_calendar_home_hrefs() {
        let principal_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<multistatus xmlns="DAV:">
  <response>
    <href>/</href>
    <propstat>
      <prop>
        <current-user-principal>
          <href>/123456789/principal/</href>
        </current-user-principal>
      </prop>
      <status>HTTP/1.1 200 OK</status>
    </propstat>
  </response>
</multistatus>"#;

        assert_eq!(
            extract_first_nested_href(principal_xml, "current-user-principal").as_deref(),
            Some("/123456789/principal/")
        );

        let home_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">
  <d:response>
    <d:href>/123456789/principal/</d:href>
    <d:propstat>
      <d:prop>
        <c:calendar-home-set>
          <d:href>https://p42-caldav.icloud.com:443/123456789/calendars/</d:href>
        </c:calendar-home-set>
      </d:prop>
    </d:propstat>
  </d:response>
</d:multistatus>"#;

        assert_eq!(
            extract_first_nested_href(home_xml, "calendar-home-set").as_deref(),
            Some("https://p42-caldav.icloud.com:443/123456789/calendars/")
        );
    }

    #[test]
    fn filters_calendars_by_vevent_support_and_include_list() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<multistatus xmlns="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">
  <response>
    <href>/123/calendars/</href>
    <propstat><prop><resourcetype><collection/></resourcetype></prop></propstat>
  </response>
  <response>
    <href>/123/calendars/home/</href>
    <propstat><prop>
      <resourcetype><collection/><c:calendar/></resourcetype>
      <displayname>Personal</displayname>
      <c:supported-calendar-component-set><c:comp name="VEVENT"/></c:supported-calendar-component-set>
    </prop></propstat>
  </response>
  <response>
    <href>/123/calendars/tasks/</href>
    <propstat><prop>
      <resourcetype><collection/><c:calendar/></resourcetype>
      <displayname>Reminders</displayname>
      <c:supported-calendar-component-set><c:comp name="VTODO"/></c:supported-calendar-component-set>
    </prop></propstat>
  </response>
  <response>
    <href>/123/calendars/work/</href>
    <propstat><prop>
      <resourcetype><collection/><c:calendar/></resourcetype>
      <displayname>Work</displayname>
      <c:supported-calendar-component-set><c:comp name="VEVENT"/></c:supported-calendar-component-set>
    </prop></propstat>
  </response>
</multistatus>"#;

        let base = Url::parse("https://p42-caldav.icloud.com/123/calendars/").unwrap();
        let all = parse_calendar_list(xml, &base, &[]).expect("parse all failed");
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].name, "Personal");
        assert_eq!(all[1].name, "Work");

        let filtered =
            parse_calendar_list(xml, &base, &["personal".to_string()]).expect("filter failed");
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].name, "Personal");
    }

    #[test]
    fn extracts_calendar_data_from_report() {
        let report_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<multistatus xmlns="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">
  <response>
    <href>/123/calendars/home/abc.ics</href>
    <propstat>
      <prop>
        <getetag>"etag-1"</getetag>
        <c:calendar-data>BEGIN:VCALENDAR
BEGIN:VEVENT
SUMMARY:Coffee
END:VEVENT
END:VCALENDAR</c:calendar-data>
      </prop>
    </propstat>
  </response>
</multistatus>"#;

        let items = extract_calendar_data(report_xml).expect("extract failed");
        assert_eq!(items.len(), 1);
        assert!(items[0].contains("SUMMARY:Coffee"));
    }
}
