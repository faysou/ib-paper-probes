use std::collections::BTreeMap;

use jiff::Timestamp;

use crate::{BARS_QUESTION, BARS_REHEARSAL_QUESTION, checks::LogLine, record::verdict};

// Compares the last published values of each minute close with the later download
pub(crate) fn bar_history_verdict(
    events: &[LogLine],
    start: Timestamp,
    restored: Option<Timestamp>,
    sequence: &BarSequence,
) {
    let fail_or = |status| if sequence.ok { status } else { "FAIL" };
    if let Some(row) = events
        .iter()
        .find(|row| row.text.starts_with("HISTORY BARS failed "))
    {
        verdict(
            BARS_QUESTION,
            fail_or("INCONCLUSIVE"),
            &format!("{}; {} {}", sequence.detail, row.text, row.reference),
        );
        return;
    }
    let history: BTreeMap<i64, &str> = events
        .iter()
        .filter_map(|row| {
            let (close, rest) = row
                .text
                .strip_prefix("HISTORY BAR bars_1m ")?
                .split_once(' ')?;
            Some((close.parse().ok()?, rest.strip_prefix("o=")?))
        })
        .collect();
    let (Some((&published_first, _)), Some((&downloaded_first, _)), Some((&end, _))) = (
        sequence.published.first_key_value(),
        history.first_key_value(),
        history.last_key_value(),
    ) else {
        verdict(
            BARS_QUESTION,
            fail_or("NOT OBSERVED"),
            &format!("{}; no history download", sequence.detail),
        );
        return;
    };
    let first = published_first.max(downloaded_first);
    let mut compared = 0;
    let mut differences = Vec::new();
    for (close, values) in sequence.published.range(first..=end.max(first)) {
        match history.get(close) {
            Some(download) if download == values => compared += 1,
            Some(download) => differences.push(format!(
                "close={close} published [{values}] downloaded [{download}]"
            )),
            None => differences.push(format!("close={close} not in the download")),
        }
    }
    for close in history.keys().filter(|&&close| close >= first) {
        if !sequence.published.contains_key(close) {
            differences.push(format!("close={close} never published"));
        }
    }
    let covers = downloaded_first <= start.as_second()
        && restored.is_some_and(|restore| end >= restore.as_second());
    let status = if !differences.is_empty() {
        "FAIL"
    } else if covers {
        fail_or("PASS")
    } else {
        fail_or("INCONCLUSIVE")
    };
    verdict(
        BARS_QUESTION,
        status,
        &format!(
            "{compared} closes equal the download from {first} through {end}; differences {}; {}",
            if differences.is_empty() {
                "none".to_string()
            } else {
                differences.join(", ")
            },
            sequence.detail,
        ),
    );
}

// A dry run has no outage, so compare the closes it both published and downloaded
pub(crate) fn bar_history_rehearsal(events: &[LogLine]) {
    let Some(response) = events
        .iter()
        .find(|row| row.text.starts_with("HISTORY BARS "))
        .filter(|_| events.iter().any(|row| row.text.starts_with("START Dry ")))
    else {
        return;
    };
    let values = |prefix: &str| -> BTreeMap<&str, &str> {
        events
            .iter()
            .filter_map(|row| {
                let (close, rest) = row.text.strip_prefix(prefix)?.split_once(' ')?;
                Some((close, rest.split_once("o=")?.1))
            })
            .collect()
    };
    let published = values("BAR bars_1m ");
    let mut compared = 0;
    let mut differences = Vec::new();
    for (close, download) in values("HISTORY BAR bars_1m ") {
        match published.get(close) {
            Some(&live) if live == download => compared += 1,
            Some(live) => differences.push(format!(
                "close={close} published [{live}] downloaded [{download}]"
            )),
            None => {}
        }
    }
    let status = if !differences.is_empty() {
        "FAIL"
    } else if compared > 0 {
        "PASS"
    } else {
        "NOT OBSERVED"
    };
    verdict(
        BARS_REHEARSAL_QUESTION,
        status,
        &format!(
            "{compared} published closes equal the download; differences {}; {} {}",
            if differences.is_empty() {
                "none".to_string()
            } else {
                differences.join(", ")
            },
            response.text,
            response.reference,
        ),
    );
}

// Recovery passes that started on the socket the restart closed and still completed after it
pub(crate) fn old_socket_recoveries<'a, 'log>(
    logs: &'a [LogLine<'log>],
    down: Timestamp,
    up: Timestamp,
) -> Vec<&'a LogLine<'log>> {
    let mut started = None;
    logs.iter()
        .filter(|row| {
            if row
                .text
                .contains("IB order updates were missed; recovering ")
            {
                started = Some(row.time);
                false
            } else {
                row.time >= up
                    && row.text.contains("IB order recovery done")
                    && started.is_none_or(|time| time < down)
            }
        })
        .collect()
}

pub(crate) struct BarSequence<'a> {
    pub(crate) ok: bool,
    pub(crate) detail: String,
    pub(crate) published: BTreeMap<i64, &'a str>,
}

pub(crate) fn bar_sequence<'a>(
    events: &[LogLine<'a>],
    stream: &str,
    span: i64,
    start: Timestamp,
    restored: Option<Timestamp>,
    corrections: &[LogLine],
) -> BarSequence<'a> {
    let prefix = format!("BAR {stream} ");
    let series: Vec<_> = events
        .iter()
        .filter_map(|row| {
            let close: i64 = row
                .text
                .strip_prefix(&prefix)?
                .split_whitespace()
                .next()?
                .parse()
                .ok()?;
            Some((row, close))
        })
        .collect();
    let Some(before) = series.iter().rposition(|(row, _)| row.time < start) else {
        return BarSequence {
            ok: false,
            detail: format!("{stream} had no baseline"),
            published: BTreeMap::new(),
        };
    };
    let series = &series[before..];
    let mut duplicates = 0;
    let mut reversed = 0;
    let mut missing = 0;
    let mut early = 0;
    let mut previous = series[0].1;
    let mut seen = BTreeMap::from([(previous, series[0].0)]);
    let mut correction_details = Vec::new();

    for (row, close) in &series[1..] {
        if row.time.as_second() < *close {
            early += 1;
        }
        if let Some(&original) = seen.get(close) {
            let close_ns = format!(" bar closing at {close}000000000 ");
            let logged = corrections.iter().find(|warning| {
                warning.time >= original.time
                    && warning.time <= row.time
                    && warning.text.contains("data::streams::bars:")
                    && warning.text.contains(&close_ns)
                    && warning.text.ends_with("they follow as a correction")
            });
            let original_values = original.text.split_once(" o=");
            let replayed_values = row.text.split_once(" o=");
            if let Some(warning) = logged
                && let Some((_, old)) = original_values
                && let Some((_, new)) = replayed_values
                && old != new
            {
                correction_details.push(format!(
                    "{} close={close} {} -> {} [{} => {}]",
                    warning.reference, original.reference, row.reference, old, new,
                ));
            } else {
                duplicates += 1;
            }
            seen.insert(*close, row);
            continue;
        }
        seen.insert(*close, row);
        if *close < previous {
            reversed += 1;
        }
        previous = *close;
    }
    for (left, right) in seen.keys().zip(seen.keys().skip(1)) {
        missing += ((right - left) / span - 1).max(0);
    }
    let (last_close, last) = seen.last_key_value().unwrap();
    let resumed =
        restored.is_some_and(|restore| last.time >= restore && *last_close >= restore.as_second());
    BarSequence {
        ok: resumed && duplicates == 0 && reversed == 0 && missing == 0 && early == 0,
        detail: format!(
            "{stream} {} through {}: {} distinct closes, {missing} missing slots, {duplicates} duplicates, {reversed} reversed, {early} before close, resumed={resumed}; {} allowed corrections {}",
            series[0].0.reference,
            last.reference,
            seen.len(),
            correction_details.len(),
            correction_details.join(", "),
        ),
        published: seen
            .iter()
            .filter_map(|(&close, row)| Some((close, row.text.split_once(" o=")?.1)))
            .collect(),
    }
}
