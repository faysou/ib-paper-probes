use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{BufWriter, Write as _},
    path::Path,
};

use jiff::Timestamp;
use rust_decimal::Decimal;

use crate::{
    REHEARSAL_QUESTION, RESTART_FILL_QUESTION,
    checks::{LogLine, execution_link_restored, orders::submitted_orders},
    record::{mask, verdict},
    session::Mode,
};

pub(crate) fn cut_fill_verdict(
    events: &[LogLine<'_>],
    cut: Option<Timestamp>,
    restore: Option<Timestamp>,
) {
    let question = "Fill during cut";
    let restored = events
        .iter()
        .any(|row| row.text == "FILL PROBE EUR cash restored=true");
    if !restored {
        verdict(
            question,
            "INCONCLUSIVE",
            "EUR cash restoration was not confirmed",
        );
        return;
    }
    let (Some(cut), Some(restore)) = (cut, restore) else {
        verdict(
            question,
            "NOT OBSERVED",
            "The option did not record both cut and restore markers",
        );
        return;
    };
    let receipt = events.iter().find(|row| {
        (row.text.starts_with("FILL PROBE execution=")
            || row.text.starts_with("FILL PROBE TWS execution="))
            && fill_executed_during(row.text, cut, restore)
    });
    if let Some(row) = receipt {
        let source = if row.text.starts_with("FILL PROBE TWS execution=") {
            "independent TWS query"
        } else {
            "adapter fill"
        };
        verdict(
            question,
            "PASS",
            &format!(
                "TWS execution time inside cut from {source}, EUR cash restored ({})",
                row.reference
            ),
        );
    } else {
        verdict(
            question,
            "NOT OBSERVED",
            "No entry execution time inside the cut",
        );
    }
}

pub(crate) fn cut_fill_recovery_verdict(
    events: &[LogLine<'_>],
    logs: &[LogLine<'_>],
    cut: Option<Timestamp>,
    restore: Option<Timestamp>,
) {
    let question = "Order recovered after link restore";
    let (Some(cut), Some(restore)) = (cut, restore) else {
        verdict(
            question,
            "NOT OBSERVED",
            "Cut and host restore markers are required",
        );
        return;
    };
    let entry_fills: Vec<_> = events
        .iter()
        .filter(|row| row.text.starts_with("FILL PROBE execution="))
        .collect();
    let adapter = entry_fills
        .iter()
        .find(|row| fill_executed_during(row.text, cut, restore));
    let witness = events.iter().find(|row| {
        row.text.starts_with("FILL PROBE TWS execution=")
            && fill_executed_during(row.text, cut, restore)
    });
    if adapter.is_none() && witness.is_none() {
        verdict(
            question,
            "NOT OBSERVED",
            "No entry execution time inside the cut",
        );
        return;
    }
    let link = logs
        .iter()
        .find(|row| row.time >= cut && execution_link_restored(row.text));
    let Some(link) = link else {
        verdict(
            question,
            "INCONCLUSIVE",
            "No execution link restore notice (1101 or 1102)",
        );
        return;
    };
    if let Some(row) = adapter {
        let (status, evidence) = cut_fill_order(row_order(row), events, link, logs);
        verdict(question, status, &evidence);
        return;
    }
    if let Some(row) = witness
        && let ("FAIL", evidence) = order_fills_check(events, row_order(row))
    {
        verdict(question, "FAIL", &evidence);
        return;
    }

    let terminal = events.iter().find(|row| {
        row.time >= link.time
            && row.text.starts_with("FILL PROBE TWS terminal ")
            && row.text.contains(" status=Filled ")
    });
    let accepted = events.iter().find(|row| {
        row.time >= link.time && row.text == "FILL PROBE adapter at shutdown status=ACCEPTED"
    });
    if let (Some(terminal), Some(accepted)) = (terminal, accepted) {
        verdict(
            question,
            "FAIL",
            &format!(
                "TWS reports Filled ({}) while the adapter remains Accepted ({})",
                terminal.reference, accepted.reference
            ),
        );
    } else {
        verdict(
            question,
            "INCONCLUSIVE",
            "Independent TWS query found the fill, but adapter recovery could not be confirmed",
        );
    }
}

pub(crate) fn row_order<'a>(row: &LogLine<'a>) -> &'a str {
    row.text
        .rsplit_once(" ref=")
        .map_or("", |(_, reference)| reference)
}

// Each published execution of an entry needs its receipts, and the set must match TWS
pub(crate) fn cut_fill_order(
    reference: &str,
    events: &[LogLine<'_>],
    link: &LogLine<'_>,
    logs: &[LogLine<'_>],
) -> (&'static str, String) {
    let (mut status, fills) = order_fills_check(events, reference);
    let mut evidence = Vec::new();
    for row in events
        .iter()
        .filter(|row| row.text.starts_with("FILL PROBE execution=") && row_order(row) == reference)
    {
        let (result, detail) = cut_fill_receipt(row, link, logs);
        status = worse_status(status, result);
        evidence.push(detail);
    }
    evidence.push(fills);
    (status, evidence.join("; "))
}

pub(crate) fn worse_status(left: &'static str, right: &'static str) -> &'static str {
    let rank = |status| match status {
        "FAIL" => 2,
        "INCONCLUSIVE" => 1,
        _ => 0,
    };
    if rank(right) > rank(left) {
        right
    } else {
        left
    }
}

// The executions TWS lists for an order must each be published once, with their quantity, price,
// and fee
pub(crate) fn order_fills_check(events: &[LogLine<'_>], reference: &str) -> (&'static str, String) {
    let mut published = BTreeMap::<&str, Vec<&LogLine<'_>>>::new();
    let mut listed = BTreeMap::new();
    for row in events.iter().filter(|row| row_order(row) == reference) {
        let fields = row
            .text
            .strip_prefix("FILL PROBE execution=")
            .or_else(|| row.text.strip_prefix("FILL OFFSET execution="));
        if let Some(id) = fields.and_then(|fields| fields.split_whitespace().next()) {
            published.entry(id).or_default().push(row);
        } else if let Some(id) = row
            .text
            .strip_prefix("FILL LISTED execution=")
            .and_then(|fields| fields.split_whitespace().next())
        {
            listed.insert(id, row);
        }
    }
    let mut problems = Vec::new();
    for (id, rows) in &published {
        if rows.len() > 1 {
            problems.push(format!("Expected one event for {id}, saw {}", rows.len()));
        }
    }
    let mut total = Decimal::ZERO;
    if !listed.is_empty() {
        for (id, listing) in &listed {
            if !published.contains_key(id) {
                problems.push(format!(
                    "TWS execution {id} was not published ({})",
                    listing.reference
                ));
            }
        }
        for (id, rows) in &published {
            let row = rows[0];
            let Some(listing) = listed.get(id) else {
                problems.push(format!(
                    "TWS does not list execution {id} ({})",
                    row.reference
                ));
                continue;
            };
            for field in ["quantity", "price", "fee"] {
                let reported = fill_amount(row.text, field);
                let traded = fill_amount(listing.text, field)
                    .zip(reported)
                    .map(|(traded, reported)| traded.round_dp(reported.scale()));
                if reported.is_none() || reported != traded {
                    problems.push(format!(
                        "execution {id} {field} differs from TWS ({}, {})",
                        row.reference, listing.reference
                    ));
                }
            }
            total += fill_amount(row.text, "quantity").unwrap_or_default();
        }
    }
    if !problems.is_empty() {
        ("FAIL", problems.join(", "))
    } else if listed.is_empty() {
        (
            "INCONCLUSIVE",
            format!("TWS listed no execution for {reference}"),
        )
    } else {
        (
            "PASS",
            format!(
                "{} executions of {reference} published once each, quantity {total}",
                listed.len()
            ),
        )
    }
}

pub(crate) fn fill_amount(text: &str, field: &str) -> Option<Decimal> {
    text.split_whitespace()
        .find_map(|word| word.strip_prefix(field)?.strip_prefix('='))?
        .parse()
        .ok()
}

// The fill made before the restart must be published once, and nothing again afterwards. A dry
// run rehearses the same checks, and the cash check, without a restart
pub(crate) fn restart_fill_verdict(
    events: &[LogLine<'_>],
    logs: &[LogLine<'_>],
    mode: Mode,
    down: Option<Timestamp>,
    up: Option<Timestamp>,
) {
    let rehearsal = mode == Mode::Dry;
    let question = if rehearsal {
        REHEARSAL_QUESTION
    } else {
        RESTART_FILL_QUESTION
    };
    let mut status = "PASS";
    let mut evidence = Vec::new();
    let mut entry_filled = false;
    for (tag, id) in submitted_orders(events) {
        let traded = events
            .iter()
            .any(|row| row.text.starts_with("FILL ") && row_order(row) == id);
        if !tag.starts_with("cut-fill-") || !traded {
            continue;
        }
        entry_filled |= tag == "cut-fill-entry";
        let (result, detail) = order_fills_check(events, id);
        status = worse_status(status, result);
        evidence.push(detail);
    }
    for row in logs
        .iter()
        .filter(|row| row.text.to_ascii_lowercase().contains("duplicate fill"))
    {
        status = "FAIL";
        evidence.push(format!("duplicate fill {}", row.reference));
    }
    for row in events.iter().filter(|row| {
        row.text.starts_with("FILL PROBE skipped")
            || row.text.starts_with("FILL PROBE listing failed")
            || row
                .text
                .starts_with("FILL PROBE restart position not verified")
    }) {
        evidence.push(format!("{} {}", row.text, row.reference));
    }
    if rehearsal {
        let cash = events
            .iter()
            .find(|row| row.text.starts_with("FILL PROBE EUR cash restored="));
        status = worse_status(
            status,
            match cash.map(|row| row.text.ends_with("=true")) {
                Some(true) => "PASS",
                Some(false) => "FAIL",
                None => "INCONCLUSIVE",
            },
        );
        evidence.push(cash.map_or_else(
            || "EUR cash was not checked".to_string(),
            |row| format!("{} {}", row.text, row.reference),
        ));
    }
    let settled = events.iter().any(|row| {
        row.text == "FILL PROBE settled" && (rehearsal || down.is_some_and(|down| row.time < down))
    });
    if status != "FAIL" {
        let reason = if !rehearsal && (down.is_none() || up.is_none()) {
            Some("No API restart was recorded")
        } else if !settled {
            Some("The fill or its offset did not finish in time")
        } else if !entry_filled {
            Some("The entry did not fill")
        } else {
            None
        };
        if let Some(reason) = reason {
            status = "NOT OBSERVED";
            evidence.insert(0, reason.to_string());
        }
    }
    verdict(question, status, &evidence.join("; "));
}

pub(crate) fn cut_fill_receipt(
    row: &LogLine<'_>,
    link: &LogLine<'_>,
    logs: &[LogLine<'_>],
) -> (&'static str, String) {
    let source = if row.text.contains(" source=recovery ") && row.time >= link.time {
        "recovery"
    } else if row.text.contains(" source=live ") {
        "live frame"
    } else {
        return (
            "INCONCLUSIVE",
            "The adapter fill source could not be confirmed".to_string(),
        );
    };
    let fee = row.text.split_once(" fee=").map_or("-", |(_, fee)| fee);
    let fee = fee.split_once(" ref=").map_or(fee, |(fee, _)| fee);
    let reported = fee
        .split_whitespace()
        .next()
        .and_then(|amount| amount.parse::<Decimal>().ok())
        .filter(|&amount| amount > Decimal::ZERO);
    let Some(reported) = reported else {
        return (
            "FAIL",
            format!(
                "Entry fill from {source} has no positive fee ({})",
                row.reference
            ),
        );
    };
    let Some((commission, amount)) = cut_fill_wire_amount(row, logs, "CommissionReport", "fee=")
    else {
        return (
            "INCONCLUSIVE",
            format!(
                "One adapter entry fill from {source}, fee {fee}, without a matching commission receipt ({})",
                row.reference
            ),
        );
    };
    if amount != reported {
        return (
            "FAIL",
            format!(
                "Entry fill from {source} reports {fee}, but TWS sent fee {amount} ({}, {})",
                row.reference, commission.reference
            ),
        );
    }
    let price = row
        .text
        .split_once(" price=")
        .and_then(|(_, fields)| fields.split_whitespace().next())
        .unwrap_or("-");
    let Some((execution, traded)) = cut_fill_wire_amount(row, logs, "ExecutionData", "price=")
    else {
        return (
            "INCONCLUSIVE",
            format!(
                "One adapter entry fill from {source}, price {price}, without a matching execution receipt ({})",
                row.reference
            ),
        );
    };
    if price.parse::<Decimal>() != Ok(traded) {
        return (
            "FAIL",
            format!(
                "Entry fill from {source} reports price {price}, but TWS sent {traded} ({}, {})",
                row.reference, execution.reference
            ),
        );
    }
    (
        "PASS",
        format!(
            "Entry fill from {source}, price {price}, fee {fee} ({}, {}, {}, {})",
            row.reference, link.reference, execution.reference, commission.reference
        ),
    )
}

pub(crate) fn cut_fill_batch_recovery_verdict(
    events: &[LogLine<'_>],
    logs: &[LogLine<'_>],
    cut: Option<Timestamp>,
    restore: Option<Timestamp>,
) {
    let question = "Order recovered after link restore";
    let (Some(cut), Some(restore)) = (cut, restore) else {
        verdict(
            question,
            "INCONCLUSIVE",
            "Cut and host restore markers are required",
        );
        return;
    };
    let mut adapter = BTreeMap::new();
    let mut witness = BTreeMap::new();
    for row in events {
        let Some((start, reference)) = row.text.rsplit_once(" ref=") else {
            continue;
        };
        let (prefix, reports) = if start.starts_with("FILL PROBE TWS execution=") {
            ("FILL PROBE TWS execution=", &mut witness)
        } else if start.starts_with("FILL PROBE execution=") {
            ("FILL PROBE execution=", &mut adapter)
        } else {
            continue;
        };
        if let Some(execution) = start
            .strip_prefix(prefix)
            .and_then(|fields| fields.split_whitespace().next())
        {
            reports
                .entry((reference, execution))
                .or_insert_with(Vec::new)
                .push(row);
        }
    }
    let during_cut = |rows: &Vec<&LogLine<'_>>| {
        rows.iter()
            .any(|row| fill_executed_during(row.text, cut, restore))
    };
    let targets = adapter
        .iter()
        .filter(|(_, reports)| during_cut(reports))
        .chain(witness.iter().filter(|(_, reports)| during_cut(reports)))
        .map(|(&key, _)| key)
        .collect::<BTreeSet<_>>();
    if targets.is_empty() {
        verdict(
            question,
            "NOT OBSERVED",
            "No entry execution time inside the cut",
        );
        return;
    }
    let Some(link) = logs
        .iter()
        .find(|row| row.time >= cut && execution_link_restored(row.text))
    else {
        verdict(
            question,
            "INCONCLUSIVE",
            "No execution link restore notice (1101 or 1102)",
        );
        return;
    };
    let mut status = "PASS";
    let mut evidence = Vec::new();
    let targets: BTreeMap<_, _> = targets.into_iter().collect();
    for (reference, execution) in targets {
        let (result, detail) = if adapter.keys().any(|&(id, _)| id == reference) {
            cut_fill_order(reference, events, link, logs)
        } else if let ("FAIL", detail) = order_fills_check(events, reference) {
            ("FAIL", detail)
        } else if events.iter().any(|row| {
            row.text == format!("FILL PROBE adapter at shutdown status=ACCEPTED ref={reference}")
        }) {
            (
                "FAIL",
                format!("TWS execution {execution} while the adapter remains Accepted"),
            )
        } else {
            (
                "INCONCLUSIVE",
                format!("TWS execution {execution} has no matching adapter fill"),
            )
        };
        status = worse_status(status, result);
        evidence.push(format!("{reference} {result} {detail}"));
    }
    verdict(question, status, &evidence.join("; "));
}

pub(crate) fn cut_fill_wire_amount<'a, 'log>(
    fill: &LogLine<'_>,
    logs: &'a [LogLine<'log>],
    message: &str,
    field: &str,
) -> Option<(&'a LogLine<'log>, Decimal)> {
    let execution_id = fill
        .text
        .strip_prefix("FILL PROBE execution=")?
        .split_whitespace()
        .next()?;
    let kind = format!(" type={message} ");
    logs.iter().rev().find_map(|wire| {
        if wire.time > fill.time
            || !wire.text.starts_with("WIRE EXEC ")
            || !wire.text.contains(&kind)
            || !wire
                .text
                .split_whitespace()
                .any(|field| field.strip_prefix("exec_id=") == Some(execution_id))
        {
            return None;
        }
        let amount = wire
            .text
            .split_whitespace()
            .find_map(|value| value.strip_prefix(field))?
            .parse::<Decimal>()
            .ok()?;
        (amount > Decimal::ZERO).then_some((wire, amount))
    })
}

pub(crate) fn fill_executed_during(text: &str, cut: Timestamp, restore: Timestamp) -> bool {
    text.split_once(" executed=")
        .and_then(|(_, fields)| fields.split_whitespace().next())
        .and_then(|stamp| stamp.parse::<Timestamp>().ok())
        .is_some_and(|time| cut <= time && time < restore)
}

pub(crate) fn fee_sequence_verdict(
    dir: &Path,
    events: &[LogLine<'_>],
    logs: &[LogLine<'_>],
) -> anyhow::Result<()> {
    let question = "Fill commission sequence";
    let mut fills = BTreeMap::<_, Vec<_>>::new();
    for row in events
        .iter()
        .filter(|row| row.text.starts_with("FILL adapter "))
    {
        if let Some(id) = row
            .text
            .split_once(" execution=")
            .and_then(|(_, fields)| fields.split_whitespace().next())
        {
            fills.entry(id).or_default().push(row);
        }
    }
    let dropped = logs
        .iter()
        .filter(|row| row.text.to_ascii_lowercase().contains("duplicate fill"))
        .map(|row| row.reference.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    if fills.is_empty() {
        if dropped.is_empty() {
            verdict(question, "NOT OBSERVED", "No observer order filled");
        } else {
            verdict(question, "FAIL", &format!("Duplicate fill {dropped}"));
        }
        return Ok(());
    }
    let mut output = BufWriter::new(File::create(dir.join("fill-fees.log"))?);
    let mut incomplete = 0;
    let repeated = fills.values().filter(|events| events.len() > 1).count();
    for (id, events) in &fills {
        let mut sequence: Vec<_> = events
            .iter()
            .map(|row| (row.time, "adapter", row.text))
            .collect();
        let mut executions = 0;
        let mut fallback = false;
        let wire_id = format!("exec_id={id}");
        for row in logs {
            if row
                .text
                .contains(&format!("execDetails execution_id={id} "))
            {
                executions += 1;
                sequence.push((row.time, "execution", row.text));
            } else if row
                .text
                .contains(&format!("commissionReport execution_id={id} "))
            {
                let kind = if row.text.contains(" commission=-1 ")
                    || row.text.contains(" commission=-1.0 ")
                {
                    "pending-fee"
                } else {
                    "confirmed-fee"
                };
                sequence.push((row.time, kind, row.text));
            } else if row.text.starts_with("WIRE EXEC ")
                && row.text.split_whitespace().any(|field| field == wire_id)
            {
                if row.text.contains(" type=ExecutionData ") {
                    executions += 1;
                    sequence.push((row.time, "execution-wire", row.text));
                } else if row.text.contains(" type=CommissionReport ") {
                    sequence.push((row.time, "commission-wire", row.text));
                }
            } else if row.text.contains(id) && row.text.contains("emitting with zero commission") {
                fallback = true;
                sequence.push((row.time, "zero-fee-fallback", row.text));
            }
        }
        if executions == 0 || events.len() != 1 {
            incomplete += 1;
        }
        sequence.sort_by_key(|(stamp, _, _)| *stamp);
        writeln!(
            output,
            "execution={id} adapter_events={} fallback={fallback}",
            events.len()
        )?;
        for (stamp, event, text) in sequence {
            writeln!(output, "{stamp} {event} {}", mask(text))?;
        }
    }
    output.flush()?;
    verdict(
        question,
        if repeated > 0 || !dropped.is_empty() {
            "FAIL"
        } else if incomplete == 0 {
            "PASS"
        } else {
            "INCONCLUSIVE"
        },
        &format!(
            "{} executions recorded, {incomplete} without an execution receipt or exactly one fill event, {repeated} published twice; duplicate fill lines {}. See fill-fees.log",
            fills.len(),
            if dropped.is_empty() { "none" } else { &dropped }
        ),
    );
    Ok(())
}
