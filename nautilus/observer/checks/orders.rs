use std::collections::BTreeMap;

use jiff::Timestamp;

use crate::{
    OWNING_STATUS_MAX_AGE, QUESTIONS, SNAPSHOT_TIMEOUT,
    checks::{LogLine, execution_link_restored, execution_notice, row_ref, seconds},
    record::verdict,
};

pub(crate) fn cut_orders_verdict(
    events: &[LogLine],
    logs: &[LogLine],
    cut: &LogLine,
    host_restore: Option<&LogLine>,
    window: &str,
) {
    let lost = logs
        .iter()
        .rev()
        .find(|row| row.time >= cut.time && execution_notice(row.text, 1100));
    let restored = lost.and_then(|lost| {
        logs.iter()
            .find(|row| row.time >= lost.time && execution_link_restored(row.text))
    });
    let mut open_end = false;
    let mut executions_end = false;
    let mut matched = None;
    let mut mismatch = None;
    let mut mismatch_snapshot = None;
    let mut completed = None;
    let mut mismatches = 0;
    let gate = restored
        .zip(host_restore)
        .map(|(execution, host)| execution.time.max(host.time));
    if let Some(gate) = gate {
        let mut query_start = None;
        for (index, row) in events
            .iter()
            .enumerate()
            .filter(|(_, row)| row.time >= gate)
        {
            match row.text {
                "SNAPSHOT querying TWS on independent client" => {
                    query_start = Some(index);
                    open_end = false;
                    executions_end = false;
                }
                text if query_start.is_some() && text.starts_with("TWS OPEN END count=") => {
                    open_end = true;
                }
                text if open_end && text.starts_with("TWS EXEC END count=") => {
                    executions_end = true;
                }
                "SNAPSHOT compared match=true" if executions_end => matched = Some(row),
                "SNAPSHOT compared match=false" if executions_end => {
                    mismatch = Some(row);
                    mismatch_snapshot = query_start.map(|start| &events[start..=index]);
                    mismatches += 1;
                }
                "SNAPSHOT compared settling" if executions_end => mismatches = 0,
                "SNAPSHOT recovery complete match=false" if mismatches >= 2 => {
                    completed = Some(row);
                }
                "SNAPSHOT recovery incomplete at 60s deadline" => completed = Some(row),
                _ => {}
            }
        }
    }
    let action = |prefix: &str| {
        events
            .iter()
            .find(|row| row.time >= cut.time && row.text.starts_with(prefix))
    };
    let submit = action("ORDER during-cut submit ");
    let cancel = action("CANCEL during-cut O-");
    let third = action("ORDER after-1100 submit ");
    let mut held = None;
    let status = if submit.is_none() || cancel.is_none() {
        "INCONCLUSIVE"
    } else if matched.is_some() {
        "PASS"
    } else if let Some(deadline) = completed.filter(|row| row.text.ends_with("match=false")) {
        held = mismatch_snapshot.zip(gate).and_then(|(snapshot, gate)| {
            held_at_deadline(events, logs, snapshot, gate, deadline.time)
        });
        if held.is_some() { "HELD" } else { "FAIL" }
    } else {
        "INCONCLUSIVE"
    };
    let held = held.map_or_else(String::new, |detail| format!("; {detail}"));
    let (notes, failed) = cancel_notes(logs);
    let status = if failed { "FAIL" } else { status };
    verdict(
        QUESTIONS[3],
        status,
        &format!(
            "{window}; execution link restore {}; cut submit {}; cut cancel {}; post-1100 submit {}; fresh match {}; fresh mismatch {}; recovery outcome {}{held}; {notes}",
            row_ref(restored),
            row_ref(submit),
            row_ref(cancel),
            row_ref(third),
            row_ref(matched),
            row_ref(mismatch),
            row_ref(completed),
        ),
    );
}

pub(crate) fn held_at_deadline(
    events: &[LogLine],
    logs: &[LogLine],
    snapshot: &[LogLine],
    gate: Timestamp,
    deadline: Timestamp,
) -> Option<String> {
    let compared = snapshot.last()?.time;
    if compared > deadline || seconds(compared, deadline) > SNAPSHOT_TIMEOUT.as_secs_f64() {
        return None;
    }
    let mut mismatches = snapshot
        .iter()
        .filter(|row| row.text.starts_with("SNAPSHOT O-") && row.text.ends_with(" match=false"));
    let comparison = mismatches.next()?;
    if mismatches.next().is_some() {
        return None;
    }
    let (reference, state) = comparison.text.strip_prefix("SNAPSHOT ")?.split_once(' ')?;
    let state = state.strip_prefix("adapter=Some(Submitted) adapter_filled=0 tws_open=")?;
    let open = state
        .strip_suffix(" tws_filled=0 match=false")?
        .parse::<bool>()
        .ok()?;
    let order_field = format!("client_order_id={reference},");
    if events.iter().any(|row| {
        row.time > comparison.time
            && row.time <= deadline
            && row.text.starts_with("ORDER ")
            && row.text.contains(&order_field)
    }) {
        return None;
    }

    let client = events.iter().find_map(|row| {
        let (_, fields) = row.text.strip_prefix("START Cut ")?.split_once(" exec=")?;
        fields.split_whitespace().next()
    })?;
    let submit = format!("execution::commands: Submitted order {reference} as IB order ID ");
    let order = logs.iter().find_map(|row| {
        let (_, order) = row.text.split_once(&submit)?;
        (row.time <= comparison.time && order.parse::<i32>().is_ok()).then_some(order)
    })?;
    let status_prefix = format!("TWS STATUS {client} {order} ");
    let open_prefix = format!("TWS OPEN {reference} ");
    let held_status = |status| matches!(status, "ApiPending" | "PendingSubmit");
    let independent = snapshot.iter().rev().find_map(|row| {
        let (status, filled) = row.text.strip_prefix(&status_prefix)?.split_once(' ')?;
        Some((row, status, filled.parse::<f64>().ok()))
    });
    let open_row = snapshot.iter().rev().find_map(|row| {
        let fields = row.text.strip_prefix(&open_prefix)?;
        let (status, filled) = fields.split_once(' ').unwrap_or((fields, "0"));
        Some((row, status, filled.parse::<f64>().ok()))
    });
    if open != open_row.is_some()
        || [independent, open_row]
            .into_iter()
            .flatten()
            .any(|(_, status, filled)| !held_status(status) || filled != Some(0.0))
    {
        return None;
    }
    let owning = logs
        .iter()
        .rev()
        .filter(|row| row.time >= gate && row.time <= deadline)
        .find_map(|row| Some((row, owning_order_status(row.text, reference, order)?)));
    let (row, status, source) = if let Some((row, status, _)) = independent.or(open_row) {
        if owning.is_some_and(|(update, status)| update.time > row.time && !held_status(status)) {
            return None;
        }
        (row, status, "independent snapshot")
    } else {
        let (row, status) = owning?;
        if !held_status(status) || seconds(row.time, deadline) > OWNING_STATUS_MAX_AGE.as_secs_f64()
        {
            return None;
        }
        (row, status, "owning-client status")
    };
    Some(format!(
        "{reference} held by TWS ({status}, zero fills); comparison {}; {source} {} {}",
        comparison.reference, row.time, row.reference
    ))
}

pub(crate) fn owning_order_status<'a>(
    text: &'a str,
    reference: &str,
    order: &str,
) -> Option<&'a str> {
    let (_, entry) = text.split_once("nautilus_interactive_brokers::execution::updates")?;
    let (_, update) = entry.split_once(": ")?;
    if let Some(open) = update.strip_prefix("Received open order: order_id=") {
        let (order_id, fields) = open.split_once(", status=")?;
        let (status, order_ref) = fields.split_once(", order_ref=")?;
        return (order_id == order && order_ref == reference).then_some(status);
    }
    if let Some(update) = update.strip_prefix("IB status ") {
        let (status, order_ref) = update.split_once(" of order ")?;
        let order_ref = order_ref.split([' ', ',']).next()?;
        return (order_ref == reference).then_some(status);
    }
    if let Some(update) = update.strip_prefix("Order status update for order ") {
        let (order_ref, status) = update.split_once(": ")?;
        return (order_ref == reference).then_some(status);
    }
    let (order_ref, update) = update.strip_prefix("Order ")?.split_once(' ')?;
    if order_ref != reference {
        return None;
    }
    if let Some(update) = update.strip_prefix("repeated IB status ") {
        return update.split_once(';').map(|(status, _)| status);
    }
    let (_, status) = update.split_once(" (IB status: ")?;
    status.strip_suffix(')')
}

pub(crate) fn submitted_orders<'a>(events: &[LogLine<'a>]) -> Vec<(&'a str, &'a str)> {
    events
        .iter()
        .filter_map(|row| {
            let (tag, rest) = row.text.strip_prefix("ORDER ")?.split_once(' ')?;
            let id = rest.strip_prefix("submit ")?.split_whitespace().next()?;
            Some((tag, id))
        })
        .collect()
}

pub(crate) fn acceptance_verdict(events: &[LogLine], logs: &[LogLine]) {
    let mut checks = Vec::new();
    let mut first_accepts = BTreeMap::new();
    let mut premature = false;
    let mut incomplete = false;
    for (tag, id) in submitted_orders(events) {
        let accepted_prefix = format!("ORDER {tag} Accepted ");
        let id_field = format!("client_order_id={id},");
        let accepted: Vec<_> = events
            .iter()
            .filter(|row| row.text.starts_with(&accepted_prefix) && row.text.contains(&id_field))
            .collect();
        let ib_accept = format!("Order {id} accepted (IB status: ");
        let ib_already = format!("Order {id} already accepted (IB status: ");
        let reference = format!("order_ref={id}");
        let working = logs.iter().find_map(|row| {
            if row.text.contains("Received open order: ") && row.text.ends_with(&reference) {
                let (_, status) = row.text.split_once(", status=")?;
                let (status, _) = status.split_once(',')?;
                if matches!(status, "PreSubmitted" | "Submitted") {
                    return Some((row, status, true));
                }
            }
            let (_, status) = row
                .text
                .split_once(&ib_accept)
                .or_else(|| row.text.split_once(&ib_already))?;
            let status = status.strip_suffix(')')?;
            matches!(status, "PreSubmitted" | "Submitted").then_some((row, status, false))
        });
        let first_accepted = accepted.first().copied();
        let filled_prefix = format!("ORDER {tag} Filled ");
        if first_accepted.is_none()
            && events
                .iter()
                .any(|row| row.text.starts_with(&filled_prefix) && row.text.contains(&id_field))
        {
            checks.push(format!(
                "{tag} {id} filled before its acknowledgement, so no Accepted is due"
            ));
            continue;
        }
        if let Some(accepted) = first_accepted {
            first_accepts.insert(id, accepted.time);
        }
        let outcome = match (first_accepted, working) {
            (Some(accepted), Some((working, _, true))) if accepted.time < working.time => {
                premature = true;
                "premature"
            }
            (Some(accepted), Some((working, _, _))) if accepted.time >= working.time => "ordered",
            _ => {
                incomplete = true;
                "timing incomplete"
            }
        };
        let when = |row: &LogLine| format!("{} {}", row.time, row.reference);
        checks.push(format!(
            "{tag} {id} {outcome}, Accepted {}, working {}, strategy Accepted count={}",
            first_accepted.map_or_else(|| "unobserved".into(), when),
            working.map_or_else(
                || "unobserved".into(),
                |(row, status, _)| format!("{status} {}", when(row))
            ),
            accepted.len(),
        ));
    }
    let problems = logs
        .iter()
        .filter_map(|row| {
            let text = row.text.to_ascii_lowercase();
            if text.contains("invalidstatetrigger") {
                let label = if let Some((_, id)) = row.text.split_once("client_order_id=")
                    && let Some((id, _)) = id.split_once(',')
                    && text.contains("did not apply orderaccepted")
                    && first_accepts.get(id).is_some_and(|time| *time < row.time)
                {
                    "InvalidStateTrigger rejected a duplicate OrderAccepted"
                } else {
                    "InvalidStateTrigger"
                };
                Some(format!("{label} {}", row.reference))
            } else if text.contains("duplicate")
                && (text.contains("order event") || text.contains("duplicate fill"))
            {
                Some(format!("duplicate event {}", row.reference))
            } else {
                None
            }
        })
        .collect::<Vec<_>>();
    let status = if premature {
        "FAIL"
    } else if checks.is_empty() {
        "NOT OBSERVED"
    } else if incomplete {
        "INCONCLUSIVE"
    } else {
        "PASS"
    };
    checks.push(format!(
        "node invalid or duplicate events: {}",
        if problems.is_empty() {
            "none".into()
        } else {
            problems.join(", ")
        }
    ));
    verdict(QUESTIONS[6], status, &checks.join("; "));
}

pub(crate) fn shutdown_verdict(events: &[LogLine], logs: &[LogLine]) {
    let stopped = events
        .iter()
        .find(|row| row.text == "NODE STOPPED")
        .or_else(|| {
            logs.iter()
                .rev()
                .find(|row| row.text.ends_with("nautilus_system::kernel: Stopped"))
        });
    let empty = events
        .iter()
        .find(|row| row.text.starts_with("LEFTOVER none:"));
    let mut checks = Vec::new();
    let mut cleanup_needed = false;
    let mut incomplete = false;
    for (tag, id) in submitted_orders(events) {
        let command = format!("CANCEL shutdown {id}");
        let requested = events.iter().find(|row| row.text == command);
        let prefix = format!("TWS CLEANUP cancel {id} ");
        let cleanup = events.iter().find(|row| row.text.starts_with(&prefix));
        if requested.is_none() && cleanup.is_none() {
            continue;
        }
        let id_field = format!("client_order_id={id},");
        let canceled = requested.zip(stopped).and_then(|(requested, stopped)| {
            logs.iter().find(|row| {
                row.time >= requested.time
                    && row.time <= stopped.time
                    && row.text.contains("<--[EVT] OrderCanceled(")
                    && row.text.contains(&id_field)
            })
        });
        let reply = format!("TWS CLEANUP {id} status=Cancelled");
        let cleaned = cleanup.and_then(|cleanup| {
            events
                .iter()
                .find(|row| row.time >= cleanup.time && row.text == reply)
        });
        cleanup_needed |= cleanup.is_some();
        incomplete |= canceled.is_none() || empty.is_none();
        checks.push(format!(
            "{tag} {id}: shutdown cancel {}, node completion before stop {}, independent cleanup {}, cleanup cancellation {}",
            row_ref(requested),
            row_ref(canceled),
            cleanup.map_or(if empty.is_some() { "not needed" } else { "unconfirmed" }, |row| row.reference.as_str()),
            row_ref(cleaned),
        ));
    }
    let status = if cleanup_needed {
        "FAIL"
    } else if checks.is_empty() {
        "NOT OBSERVED"
    } else if incomplete {
        "INCONCLUSIVE"
    } else {
        "PASS"
    };
    checks.push(format!(
        "node stopped {}; zero leftover {}",
        row_ref(stopped),
        row_ref(empty)
    ));
    let (notes, failed) = cancel_notes(logs);
    checks.push(notes);
    let status = if failed { "FAIL" } else { status };
    verdict(QUESTIONS[7], status, &checks.join("; "));
}

// Lists what the adapter logged about cancels TWS had not confirmed and held orders. Returns
// `true` if a cancel failed, which can leave the order working
pub(crate) fn cancel_notes(logs: &[LogLine]) -> (String, bool) {
    let found = |needle: &str| {
        logs.iter()
            .filter(|row| row.text.contains(needle))
            .map(|row| row.reference.as_str())
            .collect::<Vec<_>>()
    };
    let mut notes = Vec::new();
    let mut failed = false;
    for (name, needle) in [
        (
            "cancel not confirmed",
            "and can still send it, so the order stays open",
        ),
        ("cancel sent again", "so the cancel goes out again"),
        ("cancel failed", "Cannot cancel IB order ID "),
        ("held order discarded", "IB discarded the held order"),
        (
            "order list not cancelled",
            "Cannot cancel the linked order list",
        ),
    ] {
        let rows = found(needle);
        if !rows.is_empty() {
            failed |= name == "cancel failed";
            notes.push(format!("{name} {}", rows.join(", ")));
        }
    }
    if notes.is_empty() {
        ("adapter cancel notes: none".to_string(), failed)
    } else {
        (
            format!("adapter cancel notes: {}", notes.join(", ")),
            failed,
        )
    }
}
