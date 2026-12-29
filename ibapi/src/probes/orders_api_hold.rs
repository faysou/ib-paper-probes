//! Whether TWS holds the first API order after a restart until someone answers a TWS window, with
//! the order precautions on, and what becomes of an order cancelled while it is held.

use std::io::IsTerminal;
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use ibapi::market_data::historical::{BarSize, ToDuration, WhatToShow};
use ibapi::orders::{Action, ApiOnly};
use ibapi::subscriptions::SubscriptionItem;
use ibapi::{Client, Error};

use super::Outcome;
use crate::instruments::eurusd;
use crate::net::{self, Operator};
use crate::orders::{self, is_working, next_before};
use crate::probe::{Args, Need, Probe};
use crate::run::Run;
use crate::tws;
use crate::updates::Updates;
use crate::verdict::{Finding, Verdict};

const CLIENT: i32 = 927;
const QUANTITY: f64 = 20_000.0;
const WAIT: Duration = Duration::from_secs(5);
const AFTER_CANCEL: Duration = Duration::from_secs(30);
const AFTER_ANSWER: Duration = Duration::from_secs(120);
const RESTART_WAIT: Duration = Duration::from_secs(600);
const REHEARSE: &str = "--rehearse";

pub const PROBE: Probe = Probe {
    name: "orders_api_hold",
    question: "With the order precautions on, does TWS hold the first API order after a restart until someone answers a TWS window?",
    steps: &[
        "untick \"Bypass Order Precautions for API Orders\", then restart TWS",
        "place a EUR.USD buy limit below the market and say whether TWS opened a window",
        "cancel the order by the API and watch for 30 s",
        "answer the window, and watch for 2 minutes",
        "tick the setting again",
    ],
    expected: "open: on 2026-12-28 TWS held every API order without a reply until someone answered a window, and orders whose cancel had drawn ApiCancelled then worked",
    places: "one EUR.USD BUY 20,000 limit 1% below the market; cancelled",
    duration: "about 10 minutes with a person at TWS, a TWS restart included",
    needs: Need::Operator,
    options: &[(
        REHEARSE,
        "go through every prompt without connecting to TWS or placing an order",
    )],
    clients: &[CLIENT],
};

const UNTICK: &str = "In TWS open Global Configuration > API > Precautions, untick \"Bypass Order Precautions for API Orders\", and click Apply, then OK. Leave the size limits as they normally are. Then press Enter.";
const RESTART: &str = "Now restart TWS: File > Exit, start it again, and log in to the paper account. Click nothing in any window TWS opens after the login. The probe notices the restart by itself and waits up to 10 minutes.";
const PLACE: &str = "TWS is back. Keep it on screen, and click nothing in it until asked. Press Enter: the probe places the first order.";
const WINDOW: &str = "Look at TWS. Is a window open that waits for an answer? Do not answer it yet. Type y or n and press Enter.";
const TITLE: &str = "Type the window's title or first line, and press Enter.";
const ANSWER: &str = "Now answer that window so that it goes ahead (Yes, OK, Accept, or Transmit). Type the button you clicked and press Enter, or n if you clicked nothing.";
const LOOK: &str = "Look behind the main window and in the Dock for a window that waits for an answer. If you find one, answer it so that it goes ahead. Type the button you clicked and press Enter, or n if there is none.";
const RESTORE: &str = "In Global Configuration > API > Precautions, tick \"Bypass Order Precautions for API Orders\" again, click OK, close any window left, and press Enter.";

/// What the run saw of its order.
#[derive(Default)]
struct Seen {
    /// `None` when TWS refused the order.
    held: Option<bool>,
    /// `y` or `n`.
    window: String,
    /// The statuses and codes the cancel drew.
    cancel: Vec<String>,
    /// The permanent id seen up to the cancel's answer.
    cancel_perm_id: i64,
    /// The button the person clicked in the window; `n` or empty for none.
    answer: String,
    /// `(status, permanent id)` of every frame and list row after the cancel, before the person
    /// answered the window.
    before: Vec<(String, i64)>,
    /// The same, from the answer on.
    after: Vec<(String, i64)>,
}

fn is_sent_on((status, _): &(String, i64)) -> bool {
    is_working(status) || status == "Filled"
}

/// Whether TWS holds a new order; `None` when it refused it.
fn hold_of(states: &[(String, i64)], codes: &[i32]) -> Option<bool> {
    // A price precaution or a price step that rejects, a rejected order, and a cancelled one
    let refused = codes.iter().any(|code| [110, 163, 201, 202].contains(code))
        || states
            .iter()
            .any(|(status, _)| matches!(status.as_str(), "Cancelled" | "Inactive"));
    let sent = states
        .iter()
        .any(|state| is_sent_on(state) || state.1 != 0);
    (!refused).then_some(!sent)
}

const HELD: &str = "TWS holds the first API order after a restart";
const OPENED: &str = "TWS opens a window for that order";
const CANCELLED: &str =
    "A cancel of the held order answers ApiCancelled with permanent id 0";
const WORKS: &str = "TWS sends the cancelled order once the window is answered";

/// The verdicts of [`HELD`], [`OPENED`], [`CANCELLED`], and [`WORKS`].
fn judge(seen: &Seen) -> [Verdict; 4] {
    let held = seen.held == Some(true);
    let dropped = seen.cancel_perm_id == 0 && seen.cancel.iter().any(|s| s == "ApiCancelled");
    let answered = !matches!(seen.answer.as_str(), "" | "n");
    // A send before the answer is not the window's doing
    let reached = held && dropped && answered && !seen.before.iter().any(is_sent_on);
    let works = seen.after.iter().any(is_sent_on);
    [
        Verdict::judge(held, seen.held == Some(false)),
        Verdict::judge(seen.window == "y", seen.window == "n"),
        Verdict::judge(held && dropped, held && !dropped && !seen.cancel.is_empty()),
        Verdict::judge(reached && works, reached && !works),
    ]
}

fn findings(seen: &Seen, evidence: [Vec<String>; 4]) -> Vec<Finding> {
    [HELD, OPENED, CANCELLED, WORKS]
        .into_iter()
        .zip(judge(seen))
        .zip(evidence)
        .map(|((claim, verdict), evidence)| Finding::new(claim, verdict, evidence))
        .collect()
}

fn unreached(why: &str) -> Vec<Finding> {
    [HELD, OPENED, CANCELLED, WORKS]
        .into_iter()
        .map(|claim| Finding::not_observed(claim, why))
        .collect()
}

async fn rehearse(run: &Run) -> Vec<Finding> {
    let mut operator = Operator::spawn(run);
    run.line(
        "step",
        "REHEARSAL: nothing connects to TWS and no order is placed",
    );
    let prompts: [(&str, &[&str]); 7] = [
        (UNTICK, &[]),
        (PLACE, &[]),
        (WINDOW, &["y", "n"]),
        (TITLE, &[]),
        (ANSWER, &[]),
        (LOOK, &[]),
        (RESTORE, &[]),
    ];
    for (number, (prompt, answers)) in prompts.into_iter().enumerate() {
        if number == 1 {
            run.line("operator", format!(">>> {RESTART}"));
        }
        if prompt == LOOK {
            run.line(
                "step",
                "a real run asks the next one in place of the last when no window opened",
            );
        }
        if operator.ask(prompt, answers).await.is_none() {
            return unreached("the input ended");
        }
    }
    unreached("rehearsal")
}

/// Asks until TWS reports that API orders no longer bypass the precautions.
async fn unticked(run: &Run, client: &Client, operator: &mut Operator) -> Result<bool, Error> {
    for _ in 0..3 {
        let (_, bypass) = tws::api_settings(client).await?;
        run.line("tws", format!("Bypass Order Precautions for API Orders: {bypass:?}"));
        if bypass == Some(false) {
            return Ok(true);
        }
        if operator.ask(UNTICK, &[]).await.is_none() {
            break;
        }
    }
    Ok(false)
}

/// Asks for a TWS restart and waits until the API port has closed and opened again.
async fn restarted(run: &Run) -> bool {
    let Ok(address) = tws::address().parse::<SocketAddr>() else {
        return false;
    };
    run.line("operator", format!(">>> {RESTART}"));
    print!("\x07");
    let deadline = Instant::now() + RESTART_WAIT;
    for wanted in [false, true] {
        while TcpStream::connect_timeout(&address, Duration::from_secs(1)).is_ok() != wanted {
            if Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        run.line(
            "step",
            if wanted {
                "TWS listens again"
            } else {
                "TWS closed the API port"
            },
        );
    }
    true
}

/// 1% below the last EUR.USD midpoint, on the 0.00005 grid, so that the order rests.
async fn resting_price(run: &Run, client: &Client) -> Result<f64, Error> {
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        let bars = client
            .historical_data(&eurusd(), BarSize::Hour)
            .what_to_show(WhatToShow::MidPoint)
            .duration(5.days())
            .fetch()
            .await;
        match bars {
            Ok(data) => {
                if let Some(bar) = data.bars.last() {
                    return Ok((bar.close * 0.99 * 20_000.0).floor() / 20_000.0);
                }
            }
            // The data farms take a while to connect after a login
            Err(e) if Instant::now() < deadline => run.line("tws", format!("no price yet: {e}")),
            Err(e) => return Err(e),
        }
        if Instant::now() >= deadline {
            return Err(Error::InvalidArgument("no EUR.USD price".into()));
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

/// The statuses and permanent ids the open and completed lists hold for the order.
async fn listed(
    run: &Run,
    client: &Client,
    order_id: i32,
    order_ref: &str,
) -> Result<Vec<(String, i64)>, Error> {
    let mut rows = orders::open_states(client, order_id).await?;
    let mut completed = client.completed_orders(ApiOnly::No).await?;
    let deadline = Instant::now() + Duration::from_secs(15);
    while let Some(item) = next_before(&mut completed, deadline).await {
        match item? {
            SubscriptionItem::Data(d) if d.order.order_ref == order_ref => {
                rows.push((d.order_state.status.to_string(), d.order.perm_id));
            }
            _ => {}
        }
    }
    run.line(
        "list",
        format!("order {order_id} in the open and completed lists: {rows:?}"),
    );
    Ok(rows)
}

/// Every status of the order in the lists and on the update stream, from `from` for `limit`.
async fn watch(
    run: &Run,
    client: &Client,
    updates: &Updates,
    order_id: i32,
    order_ref: &str,
    from: Instant,
    limit: Duration,
) -> Result<Vec<(String, i64)>, Error> {
    run.line(
        "step",
        format!("watching for {} s; there is nothing to do", limit.as_secs()),
    );
    let started = Instant::now();
    let mut states = Vec::new();
    while started.elapsed() < limit {
        tokio::time::sleep(Duration::from_secs(15).min(limit)).await;
        states.extend(listed(run, client, order_id, order_ref).await?);
    }
    states.extend(updates.states(order_id, from));
    states.sort();
    states.dedup();
    Ok(states)
}

/// Places the order and takes it through the steps after the restart.
async fn take(
    run: &Run,
    client: &Client,
    updates: &Updates,
    operator: &mut Operator,
) -> Result<Vec<Finding>, Error> {
    let price = resting_price(run, client).await?;
    if operator.ask(PLACE, &[]).await.is_none() {
        return Ok(unreached("the input ended"));
    }
    let mut seen = Seen::default();
    let order = orders::limit(Action::Buy, QUANTITY, price);
    let id = client.next_order_id();
    let placed = Instant::now();
    let contract = eurusd();
    // A listing right behind the placement is what shows a held order as ApiPending
    let (replies, early) = tokio::join!(
        orders::place(run, client, id, &contract, &order, WAIT),
        orders::open_states(client, id)
    );
    let replies = replies?;
    let early = early?;
    let mut states = updates.states(id, placed);
    states.extend(early.clone());
    let mut codes: Vec<i32> = replies.iter().filter_map(|r| r.code).collect();
    codes.extend(updates.codes(id, placed));
    seen.held = hold_of(&states, &codes);
    let held = vec![format!(
        "order {id} at {price}: listed at once {early:?}; statuses {states:?}; codes {codes:?}"
    )];

    seen.window = operator.ask(WINDOW, &["y", "n"]).await.unwrap_or_default();
    let title = if seen.window == "y" {
        operator.ask(TITLE, &[]).await.unwrap_or_default()
    } else {
        String::new()
    };
    let opened = vec![format!("you answered {:?}; title {title:?}", seen.window)];

    let from = Instant::now();
    seen.cancel = orders::sequence(&orders::cancel(run, client, id, WAIT).await?);
    seen.cancel_perm_id = updates
        .states(id, placed)
        .iter()
        .map(|(_, perm_id)| *perm_id)
        .find(|p| *p != 0)
        .unwrap_or(0);
    let cancelled = vec![format!(
        "cancel: {:?}; permanent id {}",
        seen.cancel, seen.cancel_perm_id
    )];
    let mut works = Vec::new();
    if seen.held == Some(true) {
        seen.before = watch(run, client, updates, id, &order.order_ref, from, AFTER_CANCEL).await?;
        let prompt = if seen.window == "y" { ANSWER } else { LOOK };
        let answered = Instant::now();
        seen.answer = operator.ask(prompt, &[]).await.unwrap_or_default();
        seen.after = watch(
            run,
            client,
            updates,
            id,
            &order.order_ref,
            answered,
            AFTER_ANSWER,
        )
        .await?;
        works.push(format!(
            "statuses and permanent ids before the answer: {:?}",
            seen.before
        ));
        works.push(format!("you clicked {:?}", seen.answer));
        works.push(format!(
            "statuses and permanent ids after it: {:?}",
            seen.after
        ));
    } else {
        works.push("not run: TWS did not hold the order".to_string());
    }
    let cleanup = orders::sequence(&orders::cancel(run, client, id, WAIT).await?);
    works.push(format!("cleanup cancel: {cleanup:?}"));
    Ok(findings(&seen, [held, opened, cancelled, works]))
}

pub async fn run(run: Run, args: Args) -> Outcome {
    if args.has(REHEARSE) {
        return Ok(rehearse(&run).await);
    }
    if !std::io::stdin().is_terminal() || net::unattended() {
        return Ok(unreached("no terminal: a person has to act in TWS"));
    }
    let mut operator = Operator::spawn(&run);
    let client = tws::connect(&run, CLIENT).await?;
    let ready = unticked(&run, &client, &mut operator).await?;
    client.disconnect().await;
    if !ready {
        return Ok(unreached(
            "Bypass Order Precautions for API Orders is still ticked",
        ));
    }
    if !restarted(&run).await {
        return Ok(unreached("no TWS restart seen"));
    }
    let client = tws::connect_retrying(&run, CLIENT, RESTART_WAIT).await?;
    let findings = if unticked(&run, &client, &mut operator).await? {
        let updates = Updates::watch(&run, &client, "client").await?;
        take(&run, &client, &updates, &mut operator).await?
    } else {
        unreached("Bypass Order Precautions for API Orders is ticked after the restart")
    };
    operator.ask(RESTORE, &[]).await;
    let (_, bypass) = tws::api_settings(&client).await?;
    run.line(
        "tws",
        format!("Bypass Order Precautions for API Orders: {bypass:?}"),
    );
    client.disconnect().await;
    Ok(findings)
}

#[cfg(test)]
mod tests {
    use super::*;
    use Verdict::{Confirmed, NotObserved, Refuted};

    fn states(rows: &[(&str, i64)]) -> Vec<(String, i64)> {
        rows.iter()
            .map(|(status, perm_id)| ((*status).into(), *perm_id))
            .collect()
    }

    fn seen(held: Option<bool>, window: &str, cancel: &str, answer: &str) -> Seen {
        Seen {
            held,
            window: window.into(),
            cancel: vec![cancel.into()],
            answer: answer.into(),
            ..Seen::default()
        }
    }

    #[test]
    fn a_new_order_is_held_until_tws_shows_it_sent_or_refused() {
        assert_eq!(hold_of(&[], &[]), Some(true));
        assert_eq!(hold_of(&states(&[("ApiPending", 0)]), &[]), Some(true));
        assert_eq!(hold_of(&states(&[("PreSubmitted", 0)]), &[]), Some(false));
        assert_eq!(hold_of(&states(&[("PendingSubmit", 7)]), &[]), Some(false));
        assert_eq!(hold_of(&[], &[399, 163]), None);
        assert_eq!(hold_of(&states(&[("Inactive", 0)]), &[]), None);
    }

    #[test]
    fn a_held_order_that_works_once_the_window_is_answered() {
        let mut seen = seen(Some(true), "y", "ApiCancelled", "Yes");
        seen.after = states(&[("Submitted", 7)]);
        assert_eq!(judge(&seen), [Confirmed; 4]);
    }

    #[test]
    fn the_last_claim_needs_a_held_order_cancelled_and_a_window_answered() {
        let works = |held, cancel: &str, answer: &str, before: &[(&str, i64)], after| {
            let mut seen = seen(held, "y", cancel, answer);
            seen.before = states(before);
            seen.after = states(after);
            judge(&seen)[3]
        };
        let quiet: &[(&str, i64)] = &[("ApiCancelled", 0), ("Cancelled", 7)];
        let sent: &[(&str, i64)] = &[("Submitted", 0)];
        assert_eq!(works(Some(true), "ApiCancelled", "OK", &[], quiet), Refuted);
        assert_eq!(works(Some(true), "ApiCancelled", "OK", &[], sent), Confirmed);
        assert_eq!(works(Some(true), "ApiCancelled", "n", &[], sent), NotObserved);
        assert_eq!(works(Some(true), "ApiCancelled", "", &[], sent), NotObserved);
        assert_eq!(works(Some(true), "Cancelled", "OK", &[], sent), NotObserved);
        assert_eq!(works(Some(false), "ApiCancelled", "OK", &[], sent), NotObserved);
        assert_eq!(works(Some(true), "ApiCancelled", "OK", sent, sent), NotObserved);
    }

    #[test]
    fn a_run_with_no_window_and_a_sent_order() {
        assert_eq!(
            judge(&seen(Some(false), "n", "Cancelled", "")),
            [Refuted, Refuted, NotObserved, NotObserved]
        );
        assert_eq!(judge(&Seen::default()), [NotObserved; 4]);
        assert_eq!(
            judge(&seen(Some(true), "n", "Cancelled", "n")),
            [Confirmed, Refuted, Refuted, NotObserved]
        );
    }
}
