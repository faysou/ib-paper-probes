use std::{collections::BTreeMap, fs, path::Path};

use jiff::Timestamp;
use nautilus_core::UnixNanos;

use crate::{
    checks::{LogLine, execution_notice, mark_at, seconds},
    record::{line, verdict},
};

pub(crate) fn phase_value<'a>(marks: &'a str, prefix: &str) -> Option<&'a str> {
    marks
        .lines()
        .rev()
        .find_map(|line| line.split_once(' ')?.1.strip_prefix(prefix))
}

pub(crate) fn cash_hmds_ready(log: &str, now: Timestamp) -> bool {
    for line in log.lines().rev() {
        let Some((stamp, text)) = line.split_once(' ') else {
            continue;
        };
        if text.contains("[2105]") {
            return false;
        }
        if text.contains("[2106]") && text.trim_end().ends_with(":cashhmds") {
            return stamp
                .parse::<Timestamp>()
                .is_ok_and(|stamp| seconds(stamp, now) >= 15.0);
        }
    }
    false
}

pub(crate) fn outage_tick_verdict(
    dir: &Path,
    events: &[LogLine<'_>],
    logs: &[LogLine<'_>],
    marks: &str,
) -> anyhow::Result<()> {
    let question = "Historical ticks across cut";
    if let Some(reason) = phase_value(marks, "HISTORY_NOT_OBSERVED ") {
        verdict(question, "NOT OBSERVED", reason);
        return Ok(());
    }
    let before = phase_value(marks, "HISTORY_SELECTED ").unwrap_or("before");
    let arm_mark = if before == "before" {
        "HISTORY_START".to_owned()
    } else {
        format!("HISTORY_START {before}")
    };
    let (Some(armed), Some(cut), Some(restore)) = (
        mark_at(marks, &arm_mark),
        mark_at(marks, "CUT"),
        mark_at(marks, "RESTORE"),
    ) else {
        verdict(
            question,
            "NOT OBSERVED",
            "Tick request or outage marker missing",
        );
        return Ok(());
    };
    let Some(page_sent) = mark_at(marks, "HISTORY_PAGE_SENT") else {
        verdict(
            question,
            "INCONCLUSIVE",
            "No next page confirmed in flight before the cut",
        );
        return Ok(());
    };
    let boundary = logs
        .iter()
        .find(|row| row.time == page_sent && row.text.starts_with("WIRE OUT historical-ticks "))
        .and_then(|row| row.text.split_once(" end="))
        .and_then(|(_, end)| end.parse::<Timestamp>().ok());
    let Some(mut boundary) = boundary else {
        verdict(
            question,
            "INCONCLUSIVE",
            "No wire end bound for the page in flight",
        );
        return Ok(());
    };
    let loss = logs.iter().find(|row| {
        row.time >= cut
            && (execution_notice(row.text, 1100)
                || row
                    .text
                    .contains("Connection error detected, attempting to reconnect"))
    });
    let loss_time = loss.map_or(cut, |row| row.time);
    let loss_source = loss.map_or("CUT marker", |row| row.reference.as_str());

    let responses: BTreeMap<_, _> = [before, "during", "after", "reference"]
        .into_iter()
        .filter_map(|label| {
            events
                .iter()
                .find(|row| {
                    row.text
                        .starts_with(&format!("OUTAGE TICKS response {label} "))
                })
                .map(|row| (label, row))
        })
        .collect();
    for (label, response) in &responses {
        line(&format!(
            "OUTAGE TICKS timing {label} loss_to_response_secs={:.3} from={loss_source} response={}",
            seconds(loss_time, response.time),
            response.reference
        ));
    }
    if responses.len() != 4 {
        verdict(
            question,
            "NOT OBSERVED",
            &format!("{} of 4 terminal tick responses recorded", responses.len()),
        );
        return Ok(());
    }
    let pre_cut = responses[before];
    if pre_cut.time < cut {
        verdict(
            question,
            "NOT OBSERVED",
            &format!(
                "Pre-cut response ended at {} ({}) before CUT at {cut}",
                pre_cut.time, pre_cut.reference,
            ),
        );
        return Ok(());
    }
    if !responses["reference"].text.contains(" status=complete ") {
        verdict(
            question,
            "NOT OBSERVED",
            "The post-restore reference request failed",
        );
        return Ok(());
    }
    let request_at = |label| {
        events
            .iter()
            .find(|row| {
                row.text
                    .starts_with(&format!("OUTAGE TICKS request {label} "))
            })
            .map(|row| row.time)
    };
    let (Some(during), Some(after)) = (request_at("during"), request_at("after")) else {
        verdict(
            question,
            "FAIL",
            "Missing during-cut or restored request marker",
        );
        return Ok(());
    };
    if during < cut
        || during >= restore
        || after < restore
        || page_sent < armed
        || !tick_page_precedes_cut(marks, page_sent, cut)
    {
        verdict(
            question,
            "FAIL",
            "Request markers do not place the requests in their intended windows",
        );
        return Ok(());
    }
    // Another request for this window has not started yet, so these wire requests
    // can only be for the in-flight window. Each certifies its previous page.
    let pages = |start, stop| {
        logs.iter()
            .filter(move |row| {
                row.time >= start
                    && row.time < stop
                    && row.text.starts_with("WIRE OUT historical-ticks ")
            })
            .filter_map(|row| {
                row.text
                    .split_once(" end=")
                    .and_then(|(_, end)| end.parse::<Timestamp>().ok())
            })
    };
    if let Some(last) = pages(page_sent, responses[before].time.min(during)).next_back() {
        boundary = last;
    }
    let during_boundary = (responses[before].time <= during)
        .then(|| {
            pages(during, responses["during"].time.min(after))
                .skip(1)
                .last()
        })
        .flatten();
    let passed =
        check_saved_tick_windows(dir, &responses, before, restore, boundary, during_boundary)?;
    verdict(question, if passed.0 { "PASS" } else { "FAIL" }, &passed.1);
    Ok(())
}

pub(crate) fn tick_page_precedes_cut(marks: &str, page_sent: Timestamp, cut: Timestamp) -> bool {
    if page_sent < cut {
        return true;
    }
    if page_sent.as_second() != cut.as_second() {
        return false;
    }

    // For a whole-second CUT marker, the runner records the selected page before disabling Wi-Fi.
    let mut page_recorded = false;
    for (stamp, mark) in marks.lines().filter_map(|line| line.split_once(' ')) {
        match mark {
            "HISTORY_PAGE_SENT" => page_recorded = true,
            "CUT" => return page_recorded && !stamp.contains('.'),
            _ => (),
        }
    }
    false
}

pub(crate) fn check_saved_tick_windows(
    dir: &Path,
    responses: &BTreeMap<&str, &LogLine<'_>>,
    before: &str,
    restore: Timestamp,
    boundary: Timestamp,
    during_boundary: Option<Timestamp>,
) -> anyhow::Result<(bool, String)> {
    let mut batches = BTreeMap::new();
    for (label, response) in responses {
        if !response.text.contains(" ordered=true bounded=true ") {
            return Ok((
                false,
                format!("{label} rows are out of order or outside the window"),
            ));
        }
        let file = fs::read_to_string(dir.join(format!("ticks-{label}.rows")))?;
        let rows: Vec<_> = file
            .lines()
            .map(|row| {
                let (time, _) = row
                    .split_once('\t')
                    .ok_or_else(|| anyhow::anyhow!("invalid tick evidence"))?;
                Ok((time.parse::<u64>()?, row.to_owned()))
            })
            .collect::<anyhow::Result<_>>()?;
        batches.insert(*label, rows);
    }
    let reference = &batches["reference"];
    if responses["after"].time < restore
        || responses["reference"].time < responses["after"].time
        || !responses["after"].text.contains(" status=complete ")
        || !responses["reference"].text.contains(" status=complete ")
        || reference.len() < 2000
        || batches["after"] != *reference
    {
        return Ok((
            false,
            format!(
                "Restored and reference windows differ, are incomplete, or lack enough rows. Reference rows={}",
                reference.len()
            ),
        ));
    }
    for label in [before, "during"] {
        if responses[label].text.contains(" status=complete ") && batches[label] != *reference {
            return Ok((
                false,
                format!("{label} response claims completion and differs from the reference"),
            ));
        }
    }
    let mut kept = 0;
    for (label, page_end) in [(before, Some(boundary)), ("during", during_boundary)] {
        let Some(page_end) = page_end else {
            continue;
        };
        let cutoff = UnixNanos::from(page_end).as_u64();
        let expected_from = reference.partition_point(|(time, _)| *time < cutoff);
        let observed = &batches[label];
        let observed_from = observed.partition_point(|(time, _)| *time < cutoff);
        if expected_from == reference.len()
            || observed[observed_from..] != reference[expected_from..]
        {
            return Ok((
                false,
                format!(
                    "{label} response lost complete-page rows. Expected {}, found {}",
                    reference.len() - expected_from,
                    observed.len() - observed_from
                ),
            ));
        }
        kept += observed.len() - observed_from;
    }
    Ok((
        true,
        format!(
            "{kept} complete-page rows kept. During response rows={}. Restored and reference windows match ({} rows)",
            batches["during"].len(),
            reference.len()
        ),
    ))
}
