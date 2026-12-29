use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use rust_decimal::Decimal;

use crate::{
    BOOKING_QUESTION, CASH_QUESTION, EQUITY_QUESTION, LEDGER_SKEW_SECS, LEDGER_UPDATE_SECS,
    MAX_PRICE_MOVE_PERCENT,
    checks::{
        LogLine, execution_link_restored, field_value,
        fills::{fill_amount, order_fills_check, row_order, worse_status},
        mark_at, seconds,
        ticks::phase_value,
    },
    record::{amounts_text, verdict},
    session::Mode,
};

pub(crate) fn account_cut_verdict(events: &[LogLine<'_>], logs: &[LogLine<'_>], marks: &str) {
    let question = "Account summary across cut";
    let (Some(cut), Some(restore)) = (mark_at(marks, "CUT"), mark_at(marks, "RESTORE")) else {
        verdict(question, "NOT OBSERVED", "No cut and restore markers");
        return;
    };
    let mut counts = [0; 3];
    for event in events
        .iter()
        .filter(|event| event.text.starts_with("ACCOUNT summary update "))
    {
        let window = if event.time < cut {
            0
        } else if event.time < restore {
            1
        } else {
            2
        };
        counts[window] += 1;
    }
    let mut incoming = [0; 3];
    for row in logs.iter().filter(|row| {
        matches!(
            row.text,
            "WIRE IN protobuf msg_id=63" | "WIRE IN protobuf msg_id=64"
        )
    }) {
        let window = if row.time < cut {
            0
        } else if row.time < restore {
            1
        } else {
            2
        };
        incoming[window] += 1;
    }
    if counts == [0; 3] && incoming == [0; 3] {
        verdict(
            question,
            "NOT OBSERVED",
            "No account summary evidence in this recording",
        );
        return;
    }
    let mut active = BTreeSet::new();
    let mut opened = [0_usize; 3];
    let mut canceled = 0_usize;
    let mut unexplained = 0_usize;
    let mut replacements = BTreeSet::new();
    for (index, row) in logs.iter().enumerate() {
        if let Some(req) = row.text.strip_prefix("WIRE OUT account-summary req=") {
            let window = if row.time < cut {
                0
            } else if row.time < restore {
                1
            } else {
                2
            };
            opened[window] += 1;
            if !active.is_empty() {
                let replacement = logs
                    .iter()
                    .enumerate()
                    .skip(index.saturating_sub(50))
                    .take(101)
                    .find(|(i, event)| {
                        !replacements.contains(i)
                            && seconds(row.time, event.time).abs() <= 3.0
                            && event
                                .text
                                .contains("IB account summary resubscribed for account")
                            && (event.text.contains("new session") || event.text.contains("[1101]"))
                    });
                if let Some((i, _)) = replacement {
                    replacements.insert(i);
                    active.clear();
                } else {
                    unexplained += 1;
                }
            }
            active.insert(req);
        } else if let Some(req) = row
            .text
            .strip_prefix("WIRE OUT account-summary-cancel req=")
        {
            canceled += 1;
            active.remove(req);
        }
    }
    let starts = events
        .iter()
        .filter(|row| row.text.starts_with("START "))
        .count();
    let passed = counts[0] > 0
        && counts[2] > 0
        && incoming[0] > 0
        && incoming[2] > 0
        && starts == 1
        && opened[0] == 1
        && unexplained == 0;
    let missing = counts[0] == 0 || counts[2] == 0 || incoming[0] == 0 || incoming[2] == 0;
    let status = if unexplained > 0 || starts > 1 {
        "FAIL"
    } else if missing {
        "NOT OBSERVED"
    } else if passed {
        "PASS"
    } else {
        "FAIL"
    };
    let reason = phase_value(marks, "ACCOUNT_NOT_OBSERVED ").unwrap_or("");
    verdict(
        question,
        status,
        &format!(
            "Updates before/during/after={}/{}/{}. Summary wire frames={}/{}/{}. Node starts={starts}, wire subscribes before/during/after={}/{}/{}, cancels={canceled}, overlapping replacements={}, unexplained overlaps={unexplained}. {reason}",
            counts[0],
            counts[1],
            counts[2],
            incoming[0],
            incoming[1],
            incoming[2],
            opened[0],
            opened[1],
            opened[2],
            replacements.len()
        ),
    );
}

pub(crate) type Amounts<'a> = BTreeMap<&'a str, Decimal>;

// Reads `field=EUR:1.5,USD:2`
pub(crate) fn amounts<'a>(text: &'a str, field: &str) -> Option<Amounts<'a>> {
    field_value(text, field)?
        .split(',')
        .filter(|entry| !entry.is_empty())
        .map(|entry| {
            let (currency, amount) = entry.split_once(':')?;
            Some((currency, amount.parse().ok()?))
        })
        .collect()
}

// Published balances carry the currency precision, which the raw ledger values exceed
pub(crate) fn same_cash(published: &Amounts, ledger: &Amounts) -> bool {
    published.len() == ledger.len()
        && published.iter().all(|(currency, amount)| {
            ledger
                .get(currency)
                .is_some_and(|other| (amount - other).abs() <= Decimal::new(1, 2))
        })
}

pub(crate) fn amounts_of<'a, 'log>(
    events: &'a [LogLine<'log>],
    prefix: &str,
    field: &str,
) -> Vec<(&'a LogLine<'log>, Amounts<'a>)> {
    events
        .iter()
        .filter_map(|row| Some((row, amounts(row.text.strip_prefix(prefix)?, field)?)))
        .collect()
}

pub(crate) fn first_execution(events: &[LogLine<'_>]) -> Option<Timestamp> {
    events
        .iter()
        .filter(|row| {
            row.text.starts_with("FILL PROBE execution=")
                || row.text.starts_with("FILL PROBE TWS execution=")
        })
        .filter_map(|row| field_value(row.text, "executed")?.parse().ok())
        .min()
}

pub(crate) type Reading<'a, 'log> = (&'a LogLine<'log>, Amounts<'a>);

// `None` without a ledger read near the state. A state may hold the cash TWS has now, or the cash
// it had until one ledger update ago
pub(crate) fn ledger_problem(state: &Reading, ledgers: &[Reading]) -> Option<Option<String>> {
    let (row, cash) = state;
    let age = |ledger: &Reading| seconds(ledger.0.time, row.time);
    if !ledgers
        .iter()
        .any(|ledger| (-LEDGER_SKEW_SECS..=LEDGER_UPDATE_SECS).contains(&age(ledger)))
    {
        return None;
    }
    // The last reading before the window is what TWS still held when the window opened
    let first = ledgers
        .iter()
        .rposition(|ledger| age(ledger) >= LEDGER_UPDATE_SECS)
        .unwrap_or(0);
    if ledgers[first..]
        .iter()
        .take_while(|ledger| age(ledger) >= -LEDGER_SKEW_SECS)
        .any(|(_, ledger)| same_cash(cash, ledger))
    {
        return Some(None);
    }
    let reference = &row.reference;
    Some(Some(
        if ledgers[..first]
            .iter()
            .any(|(_, ledger)| same_cash(cash, ledger))
        {
            format!(
                "{reference} shows cash that IB's ledger had replaced more than \
                 {LEDGER_UPDATE_SECS}s before"
            )
        } else {
            format!("{reference} differs from every reading of IB's ledger around it")
        },
    ))
}

// What one execution of TWS's listing moves in each currency, the fee included
fn cash_moved(listing: &str) -> Option<[(&'static str, Decimal); 2]> {
    let quantity = fill_amount(listing, "quantity")?;
    let price = fill_amount(listing, "price")?;
    let fee = fill_amount(listing, "fee")?;
    let bought = if field_value(listing, "side")? == "BUY" {
        quantity
    } else {
        -quantity
    };
    Some([("EUR", bought), ("USD", -(bought * price + fee))])
}

// IB can send one ledger update for two fills a second apart, while the adapter publishes the cash
// after each. Such a state is the ledger from before the fills plus the first of them
fn between_fills(state: &Reading, ledgers: &[Reading], events: &[LogLine<'_>]) -> bool {
    let executed: BTreeMap<&str, Timestamp> = events
        .iter()
        .filter(|row| {
            row.text.starts_with("FILL PROBE ") || row.text.starts_with("FILL OFFSET execution=")
        })
        .filter_map(|row| {
            let id = field_value(row.text, "execution")?;
            Some((id, field_value(row.text, "executed")?.parse().ok()?))
        })
        .collect();
    let fills: BTreeMap<(Timestamp, &str), _> = events
        .iter()
        .filter_map(|row| row.text.strip_prefix("FILL LISTED "))
        .filter_map(|listing| {
            let id = field_value(listing, "execution")?;
            Some(((*executed.get(id)?, id), cash_moved(listing)?))
        })
        .collect();
    let Some(&(first, _)) = fills.keys().next() else {
        return false;
    };
    let Some((_, before)) = ledgers.iter().rev().find(|(row, _)| row.time < first) else {
        return false;
    };
    let (row, cash) = state;
    let mut expected = before.clone();
    fills.iter().any(|((executed, _), moves)| {
        for &(currency, moved) in moves {
            *expected.entry(currency).or_default() += moved;
        }
        (-LEDGER_SKEW_SECS..=LEDGER_UPDATE_SECS).contains(&seconds(*executed, row.time))
            && same_cash(cash, &expected)
    })
}

// Every account state the adapter publishes must hold the cash TWS knows, and the last one the
// cash TWS ends with
pub(crate) fn cash_verdict(events: &[LogLine<'_>], logs: &[LogLine<'_>], phases: &str, mode: Mode) {
    let (start, restored) = match mode {
        Mode::Cut => (mark_at(phases, "CUT"), mark_at(phases, "RESTORE")),
        Mode::Restart => (mark_at(phases, "PORT_DOWN"), mark_at(phases, "PORT_UP")),
        _ => (None, None),
    };
    let outage = mode != Mode::Dry;
    let states = amounts_of(events, "ACCOUNT cash ", "balances");
    let Some((last_row, last)) = states.last() else {
        verdict(
            CASH_QUESTION,
            "NOT OBSERVED",
            "No account state was recorded",
        );
        return;
    };
    let ledgers = amounts_of(events, "LEDGER IB ", "cash");
    let Some((end_row, current)) = ledgers.last() else {
        verdict(CASH_QUESTION, "INCONCLUSIVE", "IB's ledger was never read");
        return;
    };
    if outage && (start.is_none() || restored.is_none()) {
        verdict(CASH_QUESTION, "NOT OBSERVED", "No outage marker");
        return;
    }
    // The restart is detected by the API port, the cut by the notices of the execution link
    let reconnect = start.zip(restored).map(|(start, restored)| {
        logs.iter()
            .find(|row| {
                row.time >= start
                    && match mode {
                        Mode::Restart => row
                            .text
                            .ends_with("Successfully reconnected to TWS/Gateway"),
                        _ => execution_link_restored(row.text),
                    }
            })
            .map_or(restored, |row| row.time)
    });

    let before = mark_at(phases, "FILL_ARM").into_iter().chain(start).min();
    let baseline = match before {
        Some(before) => states.iter().rev().find(|(row, _)| row.time < before),
        None => states.first(),
    };
    let Some((_, baseline)) = baseline else {
        verdict(
            CASH_QUESTION,
            "INCONCLUSIVE",
            "No account state before the outage or the fill",
        );
        return;
    };
    let arrival = reconnect.and_then(|reconnect| {
        states
            .iter()
            .find(|(row, _)| row.time >= reconnect)
            .map(|(row, cash)| (reconnect, *row, cash))
    });

    let mut problems = Vec::new();
    let mut unverified = Vec::new();
    let mut open = Vec::new();
    let mut between = Vec::new();
    let mut during = 0;
    for state in &states {
        let (row, cash) = state;
        let reference = row.reference.as_str();
        if !(row.text.contains(" complete=true ") && row.text.contains(" reports_cash=true ")) {
            problems.push(format!(
                "{reference} is not a complete state of cash balances"
            ));
        }
        if let Some(missing) = baseline
            .keys()
            .find(|currency| !cash.contains_key(*currency))
        {
            problems.push(format!("{reference} lacks {missing}"));
        }
        if let Some((start, reconnect)) = start.zip(reconnect)
            && row.time >= start
            && row.time < reconnect
        {
            during += 1;
            // With the API socket down the adapter has nothing to publish from
            if mode == Mode::Restart && seconds(start, row.time) > 5.0 {
                problems.push(format!(
                    "{reference} was published while the API connection was down"
                ));
                continue;
            }
        }
        match ledger_problem(state, &ledgers) {
            None => unverified.push(reference),
            Some(Some(_)) if between_fills(state, &ledgers, events) => between.push(reference),
            Some(problem) => problems.extend(problem),
        }
    }

    match arrival {
        // A new connection gets the ledger as it is, not the next update
        Some((_, row, cash))
            if mode == Mode::Restart
                && !ledgers.iter().any(|(ledger, amounts)| {
                    seconds(ledger.time, row.time).abs() <= LEDGER_SKEW_SECS
                        && same_cash(cash, amounts)
                }) =>
        {
            problems.push(format!(
                "{} is the first state after the restart and differs from IB's ledger",
                row.reference
            ));
        }
        None if mode == Mode::Restart => {
            problems.push("No account state after the reconnect".to_string());
        }
        None if mode == Mode::Cut => {
            open.push("No account state came after the link was back".to_string());
        }
        _ => {}
    }

    if first_execution(events).is_some() && same_cash(current, baseline) {
        open.push("IB's ledger never showed the fill".to_string());
    } else if !same_cash(last, current) {
        // The ledger moved away from the last state no later than this reading
        let moved = ledgers
            .iter()
            .rposition(|(_, ledger)| same_cash(last, ledger))
            .map_or_else(
                || ledgers.iter().find(|(row, _)| row.time >= last_row.time),
                |index| ledgers.get(index + 1),
            )
            .map_or(end_row.time, |(row, _)| row.time);
        let waited = seconds(moved, end_row.time);
        if waited > LEDGER_UPDATE_SECS {
            problems.push(format!(
                "the last state {} differs from IB's ledger {waited:.0}s after it moved",
                last_row.reference
            ));
        } else {
            open.push(format!(
                "no update carried the new ledger in the {waited:.0}s recorded after it moved"
            ));
        }
    }

    let reopened = logs
        .iter()
        .filter(|row| row.text.contains("account ledger"))
        .map(|row| row.reference.as_str())
        .collect::<Vec<_>>();
    let status = if !problems.is_empty() {
        "FAIL"
    } else if !unverified.is_empty() {
        "INCONCLUSIVE"
    } else if !open.is_empty() {
        "NOT OBSERVED"
    } else {
        "PASS"
    };
    let mut evidence = problems;
    evidence.extend(open);
    if let Some((reconnect, row, _)) = arrival {
        evidence.push(format!(
            "first state {:.1}s after the reconnect ({}), {:.0}s recorded after it",
            seconds(reconnect, row.time),
            row.reference,
            seconds(reconnect, end_row.time)
        ));
    }
    evidence.push(format!(
        "{} states, {during} during the outage, {} without a ledger read near them {}",
        states.len(),
        unverified.len(),
        unverified.join(", ")
    ));
    if !between.is_empty() {
        evidence.push(format!(
            "cash between two fills, never in a ledger read, {}",
            between.join(", ")
        ));
    }
    if !reopened.is_empty() {
        evidence.push(format!("adapter ledger lines {}", reopened.join(", ")));
    }
    verdict(CASH_QUESTION, status, &evidence.join("; "));
}

pub(crate) struct Position<'a> {
    pub(crate) quantity: Decimal,
    pub(crate) currency: &'a str,
}

pub(crate) fn positions(text: &str) -> Option<BTreeMap<&str, Position<'_>>> {
    field_value(text, "positions")
        .unwrap_or_default()
        .split(',')
        .filter(|entry| !entry.is_empty())
        .map(|entry| {
            let mut parts = entry.split(':');
            let instrument = parts.next()?;
            let quantity = parts.next()?.parse().ok()?;
            let currency = parts.next()?;
            Some((instrument, Position { quantity, currency }))
        })
        .collect()
}

pub(crate) fn position_changes(before: &str, after: &str) -> Option<Vec<String>> {
    let before = positions(before)?;
    let after = positions(after)?;
    let instruments: BTreeSet<_> = before.keys().chain(after.keys()).collect();
    let quantity = |held: &BTreeMap<&str, Position>, instrument: &str| {
        held.get(instrument)
            .map_or(Decimal::ZERO, |position| position.quantity)
    };
    Some(
        instruments
            .into_iter()
            .filter(|instrument| quantity(&before, instrument) != quantity(&after, instrument))
            .map(|instrument| {
                format!(
                    "position {instrument} was {} and is {}",
                    quantity(&before, instrument),
                    quantity(&after, instrument)
                )
            })
            .collect(),
    )
}

// Equity less the cash and accrued amounts is what the holdings add. Only their prices may
// change it across the restart
pub(crate) fn equity_verdict(events: &[LogLine<'_>], phases: &str) {
    let Some(down) = mark_at(phases, "PORT_DOWN") else {
        verdict(
            EQUITY_QUESTION,
            "NOT OBSERVED",
            "No API restart was recorded",
        );
        return;
    };
    let samples = events
        .iter()
        .filter(|row| row.text.starts_with("EQUITY "))
        .collect::<Vec<_>>();
    let before = samples.iter().rev().find(|row| row.time < down);
    let state = events
        .iter()
        .find(|row| row.time > down && row.text.starts_with("ACCOUNT cash "));
    let after = state.and_then(|state| samples.iter().rev().find(|row| row.time >= state.time));
    let (Some(before), Some(after)) = (before, after) else {
        verdict(
            EQUITY_QUESTION,
            "NOT OBSERVED",
            "No equity sample before the restart and after a new account state",
        );
        return;
    };
    let (Some(changes), Some(equity), Some(later)) = (
        position_changes(before.text, after.text),
        amounts(before.text, "equity"),
        amounts(after.text, "equity"),
    ) else {
        verdict(EQUITY_QUESTION, "INCONCLUSIVE", "Unreadable equity sample");
        return;
    };
    let holdings = |row: &LogLine<'_>, currency: &str| {
        let amount = |field| {
            amounts(row.text, field)
                .and_then(|values| values.get(currency).copied())
                .unwrap_or_default()
        };
        amount("equity") - amount("balances") - amount("accrued")
    };
    let unpriced = |row: &LogLine<'_>| {
        field_value(row.text, "unpriced")
            .unwrap_or_default()
            .to_string()
    };
    let same_prices_known = unpriced(before) == unpriced(after);
    let held = positions(after.text).unwrap_or_default();
    // A forex pair adds nothing to equity that reports cash
    let priced = |currency: &str| {
        held.iter().any(|(instrument, position)| {
            position.currency == currency
                && !instrument.contains('/')
                && !unpriced(after).split(',').any(|id| id == *instrument)
        })
    };

    let mut problems = changes;
    let mut notes = Vec::new();
    let mut inconclusive = false;
    if equity.keys().ne(later.keys()) {
        problems.push("equity reports different currencies".to_string());
    }
    for currency in equity
        .keys()
        .filter(|currency| later.contains_key(*currency))
    {
        let held_before = holdings(before, currency);
        let change = holdings(after, currency) - held_before;
        let price_limit = held_before.abs() * Decimal::new(MAX_PRICE_MOVE_PERCENT, 2);
        if change.abs() <= Decimal::new(1, 2) {
        } else if !same_prices_known {
            inconclusive = true;
            notes.push(format!(
                "{currency} holdings moved {change} and the unpriced instruments changed"
            ));
        } else if priced(currency) && change.abs() <= price_limit {
            notes.push(format!("{currency} holdings moved {change} with prices"));
        } else {
            problems.push(format!(
                "{currency} equity moved {change} more than its cash"
            ));
        }
    }
    let status = if !problems.is_empty() {
        "FAIL"
    } else if inconclusive {
        "INCONCLUSIVE"
    } else {
        "PASS"
    };
    let list = |values: &Amounts| {
        amounts_text(values.iter().map(|(currency, amount)| (*currency, *amount)))
    };
    let mut evidence = problems;
    evidence.extend(notes);
    evidence.push(format!(
        "equity {} then {} ({}, {}); unpriced {}",
        list(&equity),
        list(&later),
        before.reference,
        after.reference,
        unpriced(after),
    ));
    verdict(EQUITY_QUESTION, status, &evidence.join("; "));
}

// The probe's executions are booked once each, and move both currencies of the cash and no
// position
pub(crate) fn booking_verdict(events: &[LogLine<'_>], phases: &str) {
    let Some(arm) = mark_at(phases, "FILL_ARM") else {
        return;
    };
    let mut listed = BTreeMap::new();
    for row in events {
        if let Some(fields) = row.text.strip_prefix("FILL LISTED execution=")
            && let Some(id) = fields.split_whitespace().next()
        {
            listed.insert(id, row);
        }
    }
    let published = events
        .iter()
        .filter(|row| {
            row.text.starts_with("FILL PROBE execution=")
                || row.text.starts_with("FILL OFFSET execution=")
        })
        .collect::<Vec<_>>();
    if listed.is_empty() {
        let (status, evidence) = if published.is_empty() {
            ("NOT OBSERVED", "No probe fill")
        } else {
            ("INCONCLUSIVE", "TWS listed no execution")
        };
        verdict(BOOKING_QUESTION, status, evidence);
        return;
    }

    let mut status = "PASS";
    let mut evidence = Vec::new();
    let references: BTreeSet<&str> = listed
        .values()
        .copied()
        .chain(published.iter().copied())
        .map(row_order)
        .collect();
    for reference in references {
        let (result, detail) = order_fills_check(events, reference);
        status = worse_status(status, result);
        evidence.push(detail);
    }

    let recorded = events.last().map_or(arm, |row| row.time);
    let mut flow = BTreeMap::from([("EUR", Decimal::ZERO), ("USD", Decimal::ZERO)]);
    let mut executed = arm;
    for row in listed.values() {
        let Some(moves) = cash_moved(row.text) else {
            verdict(BOOKING_QUESTION, "INCONCLUSIVE", "Unreadable TWS listing");
            return;
        };
        for (currency, moved) in moves {
            *flow.entry(currency).or_default() += moved;
        }
    }
    for row in &published {
        if let Some(time) = field_value(row.text, "executed").and_then(|time| time.parse().ok()) {
            executed = executed.max(time);
        }
    }

    let states = amounts_of(events, "ACCOUNT cash ", "balances");
    let before = states.iter().rev().find(|(row, _)| row.time < arm);
    if let (Some((before_row, before)), Some((after_row, after))) = (before, states.last()) {
        let mut off = Vec::new();
        let currencies: BTreeSet<&str> = before.keys().chain(after.keys()).copied().collect();
        for currency in currencies {
            let amount = |values: &Amounts| values.get(currency).copied().unwrap_or_default();
            let moved = amount(after) - amount(before);
            let traded = flow.get(currency).copied().unwrap_or_default();
            // Both balances are rounded to the currency precision
            if (moved - traded).abs() > Decimal::new(2, 2) {
                off.push(format!(
                    "{currency} cash moved {moved}, the executions {traded}"
                ));
            }
        }
        if !off.is_empty() {
            status = if seconds(executed, recorded) > LEDGER_UPDATE_SECS {
                "FAIL"
            } else {
                evidence.push("the ledger update may not be due yet".to_string());
                worse_status(status, "INCONCLUSIVE")
            };
            evidence.append(&mut off);
        }
        evidence.push(format!(
            "EUR and USD flow {} {} ({}, {})",
            flow["EUR"], flow["USD"], before_row.reference, after_row.reference
        ));
    } else {
        status = worse_status(status, "INCONCLUSIVE");
        evidence.push("No account state before the fill".to_string());
    }

    let samples = events
        .iter()
        .filter(|row| row.text.starts_with("EQUITY "))
        .collect::<Vec<_>>();
    let before = samples.iter().rev().find(|row| row.time < arm);
    let after = samples.last().filter(|row| row.time > executed);
    match before
        .zip(after)
        .and_then(|(before, after)| position_changes(before.text, after.text))
    {
        Some(changes) if changes.is_empty() => evidence.push("positions as before".to_string()),
        Some(changes) => {
            status = "FAIL";
            evidence.extend(changes);
        }
        None => {
            status = worse_status(status, "INCONCLUSIVE");
            evidence.push("No position sample before the fill and after it".to_string());
        }
    }
    verdict(BOOKING_QUESTION, status, &evidence.join("; "));
}
