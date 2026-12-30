pub(crate) mod account;
pub(crate) mod bars;
pub(crate) mod fills;
pub(crate) mod orders;
pub(crate) mod ticks;

use std::{fs, path::Path};

use jiff::Timestamp;

use crate::{
    BARS_QUESTION, QUESTIONS,
    checks::{
        account::{account_cut_verdict, booking_verdict, cash_verdict, equity_verdict},
        bars::{bar_history_rehearsal, bar_history_verdict, bar_sequence, old_socket_recoveries},
        fills::{
            cut_fill_batch_recovery_verdict, cut_fill_recovery_verdict, cut_fill_verdict,
            fee_sequence_verdict, restart_fill_verdict,
        },
        orders::{acceptance_verdict, cut_orders_verdict, shutdown_verdict},
        ticks::outage_tick_verdict,
    },
    record::verdict,
    session::Mode,
};

pub(crate) fn field_value<'a>(text: &'a str, field: &str) -> Option<&'a str> {
    text.split_whitespace()
        .find_map(|word| word.strip_prefix(field)?.strip_prefix('='))
}

pub(crate) fn mark_at(text: &str, name: &str) -> Option<Timestamp> {
    text.lines().find_map(|line| {
        let (time, mark) = line.split_once(' ')?;
        (mark == name).then(|| time.parse().ok()).flatten()
    })
}

pub(crate) fn execution_notice(text: &str, code: u16) -> bool {
    text.split_once("nautilus_interactive_brokers::execution::")
        .and_then(|(_, entry)| entry.split_once(": "))
        .is_some_and(|(_, message)| {
            message.starts_with(&format!("Received IB order notice: [{code}]"))
        })
}

pub(crate) fn execution_link_restored(text: &str) -> bool {
    execution_notice(text, 1101) || execution_notice(text, 1102)
}

pub(crate) fn seconds(start: Timestamp, end: Timestamp) -> f64 {
    (end.as_nanosecond() - start.as_nanosecond()) as f64 / 1e9
}

pub(crate) struct LogLine<'a> {
    pub(crate) reference: String,
    pub(crate) time: Timestamp,
    pub(crate) text: &'a str,
}

pub(crate) fn rows<'a>(name: &str, content: &'a str) -> Vec<LogLine<'a>> {
    content
        .lines()
        .enumerate()
        .filter_map(|(number, line)| {
            let (stamp, text) = line.split_once(' ')?;
            Some(LogLine {
                reference: format!("{name}:{}", number + 1),
                time: stamp.parse().ok()?,
                text,
            })
        })
        .collect()
}

pub(crate) fn write_verdicts(dir: &Path) -> anyhow::Result<()> {
    let phases = fs::read_to_string(dir.join("phase.log"))?;
    let observer = fs::read_to_string(dir.join("observer.log"))?;
    let node = fs::read_to_string(dir.join("node.log"))?;
    let events = rows("observer.log", &observer);
    let logs = rows("node.log", &node);
    let mode = events
        .iter()
        .find_map(|row| {
            Some(
                match row.text.strip_prefix("START ")?.split_whitespace().next()? {
                    "Dry" => Mode::Dry,
                    "Control" => Mode::Control,
                    "Cut" => Mode::Cut,
                    "Restart" => Mode::Restart,
                    _ => return None,
                },
            )
        })
        .ok_or_else(|| anyhow::anyhow!("No observer start in {}", dir.display()))?;
    acceptance_verdict(&events, &logs);
    shutdown_verdict(&events, &logs);
    fee_sequence_verdict(dir, &events, &logs)?;
    bar_history_rehearsal(&events);
    if matches!(mode, Mode::Dry | Mode::Cut | Mode::Restart) {
        cash_verdict(&events, &logs, &phases, mode);
        booking_verdict(&events, &phases);
    }
    if mode == Mode::Restart {
        equity_verdict(&events, &phases);
    }

    let phase_log = rows("phase.log", &phases);
    let marker = |name| phase_log.iter().find(|row| row.text == name);
    if marker("FILL_ARM").is_some() && matches!(mode, Mode::Dry | Mode::Restart) {
        let down = mark_at(&phases, "PORT_DOWN");
        restart_fill_verdict(&events, &logs, mode, down, mark_at(&phases, "PORT_UP"));
    } else if marker("FILL_ARM").is_some() {
        let cut = mark_at(&phases, "CUT");
        let restore = mark_at(&phases, "RESTORE");
        cut_fill_verdict(&events, cut, restore);
        if marker("FILL_RACE").is_some() {
            cut_fill_batch_recovery_verdict(&events, &logs, cut, restore);
        } else {
            cut_fill_recovery_verdict(&events, &logs, cut, restore);
        }
    }
    let (start, restored) = match mode {
        Mode::Dry | Mode::Control => (None, None),
        Mode::Cut => (marker("CUT"), marker("RESTORE")),
        Mode::Restart => (marker("PORT_DOWN"), marker("PORT_UP")),
    };
    if mode == Mode::Cut {
        if let Err(e) = outage_tick_verdict(dir, &events, &logs, &phases) {
            verdict(
                "Historical ticks across cut",
                "NOT OBSERVED",
                &format!("Incomplete tick evidence: {e:#}"),
            );
        }
        account_cut_verdict(&events, &logs, &phases);
    }
    let Some(start) = start else {
        for question in QUESTIONS[..6].iter().chain([&BARS_QUESTION]) {
            verdict(question, "NOT OBSERVED", "No outage marker");
        }
        return Ok(());
    };

    let during_or_after = |needle: &str| {
        logs.iter()
            .filter(|row| row.time >= start.time && row.text.contains(needle))
            .collect::<Vec<_>>()
    };
    let refs = |lines: &[&LogLine]| {
        lines
            .iter()
            .map(|row| row.reference.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let lost = during_or_after("waiting for TWS to report the HMDS farm back");
    let reopened = during_or_after("WIRE OUT historical-live");
    let inactive = during_or_after("[2107]");
    let farm = during_or_after("[2106]");
    let data_lost = during_or_after("[1101]");
    let pacing = during_or_after("pacing");
    let recent_backfills = during_or_after("WIRE OUT historical-5s");
    let recent_rt = during_or_after("WIRE OUT realtime");
    let m1 = bar_sequence(
        &events,
        "bars_1m",
        60,
        start.time,
        restored.map(|row| row.time),
        &logs,
    );
    let s5 = bar_sequence(
        &events,
        "bars_5s",
        5,
        start.time,
        restored.map(|row| row.time),
        &[],
    );
    bar_history_verdict(&events, start.time, restored.map(|row| row.time), &m1);
    let window = format!(
        "{} to {}",
        start.reference,
        restored.map_or("restore unobserved", |row| row.reference.as_str())
    );

    if mode == Mode::Cut && !lost.is_empty() {
        let first_batch = reopened.first().and_then(|sent| {
            logs.iter()
                .find(|row| row.time >= sent.time && row.text.contains("protobuf msg_id=17"))
        });
        let wait = reopened.first().zip(first_batch).map_or_else(
            || "first batch unobserved".to_string(),
            |(sent, batch)| {
                format!(
                    "{:.3}s to first historical batch {}",
                    seconds(sent.time, batch.time),
                    batch.reference
                )
            },
        );
        let status = if restored.is_none() {
            "NOT OBSERVED"
        } else if reopened.len() == 1 && first_batch.is_some() && m1.ok {
            "PASS"
        } else {
            "FAIL"
        };
        verdict(
            QUESTIONS[0],
            status,
            &format!(
                "{window}; 10182 {}; {} reopen(s) {}; farm OK {}; 2107 {}; {wait}; {}",
                refs(&lost),
                reopened.len(),
                refs(&reopened),
                refs(&farm),
                refs(&inactive),
                m1.detail,
            ),
        );
    } else {
        verdict(
            QUESTIONS[0],
            "NOT OBSERVED",
            &format!("{window}; no cut-triggered 10182"),
        );
    }

    let previous_request = logs
        .iter()
        .rev()
        .find(|row| row.time < start.time && row.text.contains("WIRE OUT historical-live req="))
        .and_then(|row| row.text.rsplit_once("req=").map(|(_, id)| id));
    let cancel = previous_request.and_then(|id| {
        let cancel = format!("WIRE OUT historical-cancel req={id}");
        logs.iter().find(|row| {
            row.text == cancel && lost.first().is_some_and(|lost| row.time >= lost.time)
        })
    });
    if let (Some(cancel), Some(id)) = (cancel, previous_request) {
        let correlated = |row: &&LogLine| {
            row.time >= cancel.time
                && row.text.contains("[366]")
                && (row.text.contains(&format!("(id={id})"))
                    || row.text.contains(&format!("(id=request {id})"))
                    || row.text.ends_with(&format!("ticker id:{id}")))
        };
        let replies: Vec<_> = logs.iter().filter(correlated).collect();
        let adapter_errors = replies
            .iter()
            .copied()
            .filter(|row| {
                row.text.starts_with("[ERROR]") && row.text.contains("nautilus_interactive_brokers")
            })
            .collect::<Vec<_>>();
        let reply = replies
            .first()
            .map_or("no correlated reply logged", |row| row.text);
        verdict(
            QUESTIONS[1],
            if replies.is_empty() {
                "NOT OBSERVED"
            } else if !adapter_errors.is_empty() {
                "FAIL"
            } else {
                "PASS"
            },
            &format!(
                "{} req={id}; {reply} {}; adapter 366 error lines {}",
                cancel.reference,
                refs(&replies),
                refs(&adapter_errors),
            ),
        );
    } else {
        verdict(
            QUESTIONS[1],
            "NOT OBSERVED",
            &format!("{window}; correlated cancel after 10182 not seen"),
        );
    }

    if mode == Mode::Cut && restored.is_some() {
        let failed_backfill = during_or_after("bars missed during the gap");
        let status = if s5.ok
            && failed_backfill.is_empty()
            && (data_lost.is_empty() || (!recent_rt.is_empty() && !recent_backfills.is_empty()))
        {
            "PASS"
        } else {
            "FAIL"
        };
        verdict(
            QUESTIONS[2],
            status,
            &format!(
                "{window}; {}; 1101 {}; 5s reopen {}; historical backfill {}; pacing {}; failed backfill {}",
                s5.detail,
                refs(&data_lost),
                refs(&recent_rt),
                refs(&recent_backfills),
                refs(&pacing),
                refs(&failed_backfill),
            ),
        );
    } else {
        verdict(QUESTIONS[2], "NOT OBSERVED", &window);
    }

    let comparison = |matched| {
        events.iter().find(|row| {
            row.time >= start.time && row.text == format!("SNAPSHOT compared match={matched}")
        })
    };
    let matched = comparison(true);
    let mismatch = comparison(false);
    if mode == Mode::Cut {
        cut_orders_verdict(&events, &logs, start, restored, &window);
    } else {
        verdict(QUESTIONS[3], "NOT OBSERVED", &window);
    }

    if let (Mode::Restart, Some(restore)) = (mode, restored) {
        let reconnected = during_or_after("transport reconnected; new session");
        let recovery = during_or_after("IB order recovery done");
        let streams_reopened = [
            "WIRE OUT quotes",
            "WIRE OUT depth",
            "WIRE OUT realtime",
            "WIRE OUT historical-live",
        ]
        .iter()
        .all(|signature| !during_or_after(signature).is_empty());
        let resumed_stream = |name: &str| {
            let prefix = format!("LAST {name} at=");
            events.iter().find(|row| {
                row.text
                    .strip_prefix(&prefix)
                    .and_then(|stamp| stamp.parse::<Timestamp>().ok())
                    .is_some_and(|stamp| stamp >= restore.time)
            })
        };
        let book = resumed_stream("book_l2");
        let account = resumed_stream("account");
        let quotes = resumed_stream("quotes");
        let stale = old_socket_recoveries(&logs, start.time, restore.time);
        let status = if reconnected.is_empty() {
            "NOT OBSERVED"
        } else if stale.is_empty()
            && m1.ok
            && s5.ok
            && streams_reopened
            && book.is_some()
            && account.is_some()
            && quotes.is_some()
            && matched.is_some()
            && !recovery.is_empty()
        {
            "PASS"
        } else {
            "FAIL"
        };
        verdict(
            QUESTIONS[4],
            status,
            &format!(
                "{window}; reconnect {}; recovery {}; old socket recovery {}; compare {}; market data reopened={streams_reopened}; resumed depth {}, account {}, quotes {}; 5s backfill {}; {}; {}",
                refs(&reconnected),
                refs(&recovery),
                if stale.is_empty() {
                    "none".to_string()
                } else {
                    refs(&stale)
                },
                row_ref(matched.or(mismatch)),
                row_ref(book),
                row_ref(account),
                row_ref(quotes),
                refs(&recent_backfills),
                m1.detail,
                s5.detail,
            ),
        );
    } else {
        verdict(QUESTIONS[4], "NOT OBSERVED", &window);
    }

    if let Some(restored) = restored {
        let quote = events
            .iter()
            .find(|row| row.time >= restored.time && row.text.starts_with("QUOTE "));
        let crossed: Vec<_> = events
            .iter()
            .filter(|row| row.time >= start.time && row.text.ends_with("crossed=true"))
            .collect();
        let idle = during_or_after("quotes subscription for")
            .into_iter()
            .filter(|row| {
                row.time >= restored.time && row.text.contains("has received no market data")
            })
            .collect::<Vec<_>>();
        let latest_quote = events
            .iter()
            .rev()
            .find(|row| row.text.starts_with("QUOTE "));
        let last_event = events
            .iter()
            .find(|row| row.text.starts_with("CANCEL shutdown"))
            .or_else(|| events.last());
        let active_at_stop = latest_quote
            .zip(last_event)
            .is_some_and(|(q, stop)| seconds(q.time, stop.time) < 40.0);
        let status = if crossed.is_empty() && quote.is_some() && active_at_stop {
            "PASS"
        } else {
            "FAIL"
        };
        verdict(
            QUESTIONS[5],
            status,
            &format!(
                "{window}; first quote {}; latest quote {}; crossed {}; idle {}; internal hold and release unavailable from adapter logs",
                row_ref(quote),
                row_ref(latest_quote),
                refs(&crossed),
                refs(&idle),
            ),
        );
    } else {
        verdict(QUESTIONS[5], "NOT OBSERVED", &window);
    }
    Ok(())
}

pub(crate) fn row_ref<'a>(row: Option<&'a LogLine<'_>>) -> &'a str {
    row.map_or("unobserved", |row| row.reference.as_str())
}
