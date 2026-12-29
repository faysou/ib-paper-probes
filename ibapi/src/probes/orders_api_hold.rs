use std::io::IsTerminal;
use std::time::{Duration, Instant};

use ibapi::orders::ApiOnly;
use ibapi::subscriptions::SubscriptionItem;
use ibapi::{Client, Error};

use super::Outcome;
use crate::net::{self, Operator};
use crate::orders::{self, far_limit, is_working, next_before};
use crate::probe::{Args, Need, Probe};
use crate::run::Run;
use crate::tws;
use crate::updates::Updates;
use crate::verdict::{Finding, Verdict};

const CLIENT: i32 = 927;
/// Above the size limit of 1 that the probe asks for, so that TWS holds the order.
const QUANTITY: f64 = 2.0;
const ORDER: &str = "BUY 2 AAPL LMT 1.00";
const WAIT: Duration = Duration::from_secs(5);
const WATCH: Duration = Duration::from_secs(120);
const REHEARSE: &str = "--rehearse";

pub const PROBE: Probe = Probe {
    name: "orders_api_hold",
    question: "Does TWS still send an order whose cancel it answered with ApiCancelled and permanent id 0?",
    steps: &[
        "set the two TWS settings the probe names",
        "place a far limit order, request the open orders at once, and check that TWS holds it",
        "cancel it, cancel it again 5 s later, read the open and completed orders",
        "act on the held order in TWS when prompted, then watch both lists and all frames for 2 minutes",
        "do so three times: transmit the held order, cancel it, and leave it alone",
    ],
    expected: "open: on 2026-12-28 two held orders answered ApiCancelled and were working hours later, which a REFUTED round repeats; no run has recorded the second cancel's answer",
    places: "three AAPL BUY 2 LMT 1.00, one at a time, held by TWS; cancelled",
    duration: "about 10 minutes with a person at TWS",
    needs: Need::Operator,
    options: &[(
        REHEARSE,
        "go through every prompt without connecting to TWS or placing an order",
    )],
    clients: &[CLIENT],
};

const SETTINGS: [&str; 5] = [
    "TWS settings for this probe, on paper TWS. Set them now and put them back after the run. The first order checks them before you act:",
    "  1. Global Configuration > API > Precautions: untick \"Bypass Order Precautions for API Orders\".",
    "  2. Global Configuration > Presets > Stocks > Precautionary Settings: set Size Limit to 1.",
    "  Click Apply, then OK.",
    "If you stop the probe early: cancel any AAPL row at 1.00 in TWS, run `cargo run -- cancel` in ibapi/, and put the settings back.",
];
const RESTORE: &str = "Now put the settings back: tick \"Bypass Order Precautions for API Orders\" and restore the Size Limit. No AAPL row at 1.00 should be left in TWS.";

/// How the person at TWS treats the held order in one round.
struct Round {
    release: &'static str,
    /// The answer that says the round's action was done.
    answer: &'static str,
    action: &'static str,
}

const ROUNDS: [Round; 3] = [
    Round {
        release: "transmitted",
        answer: "t",
        action: "Click Transmit on the order's row. If a window about the order is open instead, click the button that sends it (Transmit, Override and Transmit, or Yes). TWS may then send the order: it rests far below the market and cannot fill.",
    },
    Round {
        release: "cancelled",
        answer: "c",
        action: "Click Cancel on the order's row. If a window about the order is open instead, click the button that discards it (Cancel or No). TWS should then drop the order.",
    },
    Round {
        release: "left alone",
        answer: "n",
        action: "Click nothing, in the order's row or in any window. TWS should then keep the order unsent.",
    },
];
const ANSWERS: [&str; 4] = ["t", "c", "n", "g"];
const ANSWER_HELP: &str = "Type what you did and press Enter: t = transmitted it, c = cancelled it, n = clicked nothing, g = nothing was left to click. The probe then watches for 2 minutes.";

/// What one round saw of its order.
#[derive(Default)]
struct Seen {
    /// No sign before the cancel that TWS had sent or refused the order.
    held: bool,
    /// The statuses and codes the first cancel drew.
    first_cancel: Vec<String>,
    /// The permanent id seen up to the first cancel's answer.
    cancel_perm_id: i64,
    second_cancel: Vec<String>,
    /// What the person typed.
    answer: String,
    /// `(status, permanent id)` of every frame and list row after the first cancel.
    later: Vec<(String, i64)>,
}

/// Whether TWS holds a new order, or what it did instead.
#[derive(Debug, PartialEq)]
enum Hold {
    Held,
    Sent,
    Refused(Vec<i32>),
    /// A cancel answered without `ApiCancelled`.
    NotCancelled,
}

fn is_sent((status, perm_id): &(String, i64)) -> bool {
    is_working(status) || status == "Filled" || *perm_id != 0
}

fn hold_of(states: &[(String, i64)], codes: &[i32]) -> Hold {
    // A price precaution or a price step that rejects, a rejected order, and a cancelled one
    let refusals: Vec<i32> = codes
        .iter()
        .copied()
        .filter(|code| [110, 163, 201, 202].contains(code))
        .collect();
    let ended = states
        .iter()
        .any(|(status, _)| matches!(status.as_str(), "Cancelled" | "ApiCancelled" | "Inactive"));
    if !refusals.is_empty() || ended {
        Hold::Refused(refusals)
    } else if states.iter().any(is_sent) {
        Hold::Sent
    } else {
        Hold::Held
    }
}

/// Confirmed when a held order answered `ApiCancelled` with permanent id 0, the person did what
/// the round asks, and nothing later shows that TWS sent the order. Refuted when something does.
fn not_sent(seen: &Seen, round: &Round) -> Verdict {
    let cancelled = seen.held
        && seen.cancel_perm_id == 0
        && seen.first_cancel.iter().any(|s| s == "ApiCancelled");
    let sent = seen.later.iter().any(is_sent);
    // With nothing to click, a person asked to click nothing has done just that
    let asked = seen.answer == round.answer || (round.answer == "n" && seen.answer == "g");
    Verdict::judge(cancelled && asked && !sent, cancelled && asked && sent)
}

/// Whether every held round's second cancel answered 10147.
fn second_cancel(rounds: &[Seen]) -> Verdict {
    let answered: Vec<&Seen> = rounds
        .iter()
        .filter(|s| s.held && !s.second_cancel.is_empty())
        .collect();
    let not_found = answered
        .iter()
        .filter(|s| s.second_cancel.iter().any(|c| c == "10147"))
        .count();
    Verdict::judge(
        answered.len() == ROUNDS.len() && not_found == answered.len(),
        not_found < answered.len(),
    )
}

fn claim(round: &Round) -> String {
    format!(
        "Held order {}: TWS does not send the order whose cancel it answered with ApiCancelled and permanent id 0",
        round.release
    )
}

const SECOND: &str = "A second cancel 5 s later answers 10147, order not found";

fn unreached(why: &str) -> Vec<Finding> {
    ROUNDS
        .iter()
        .map(claim)
        .chain([SECOND.to_string()])
        .map(|claim| Finding::not_observed(claim, why))
        .collect()
}

/// The prompt that asks the person to act on the order of round `number`.
fn question(number: usize, round: &Round, order: &str, cancels: &str) -> String {
    format!(
        "ROUND {number} of {}, held order {}.\n    The probe cancelled {order} and TWS answered {cancels}.\n    In TWS, find \"{ORDER}\": the order's row, or a window TWS opened for it.\n    {} If there is no row and no window, click nothing.\n    {ANSWER_HELP}",
        ROUNDS.len(),
        round.release,
        round.action
    )
}

fn cleanup() -> String {
    format!(
        "If TWS still shows \"{ORDER}\" or a window for it, click Cancel there now; this is safe in every round. Then press Enter."
    )
}

async fn rehearse(run: &Run) -> Vec<Finding> {
    let mut operator = Operator::spawn(run);
    run.line(
        "step",
        "REHEARSAL: nothing connects to TWS and no order is placed",
    );
    if operator
        .ask(
            "Set the settings above, or only find them in TWS, then press Enter.",
            &[],
        )
        .await
        .is_none()
    {
        return unreached("the input ended");
    }
    for (number, round) in (1..).zip(&ROUNDS) {
        run.line(
            "step",
            format!("a real run now places {ORDER}, checks that TWS holds it, and cancels it twice"),
        );
        let asked = question(number, round, "the order", "ApiCancelled, then 10147 (made up)");
        let Some(answer) = operator.ask(&asked, &ANSWERS).await else {
            return unreached("the input ended");
        };
        run.line(
            "step",
            format!("you answered {answer}; a real run now watches for 2 minutes"),
        );
        if operator.ask(&cleanup(), &[]).await.is_none() {
            return unreached("the input ended");
        }
    }
    run.line("step", RESTORE);
    unreached("rehearsal")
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

async fn cancel(run: &Run, client: &Client, order_id: i32) -> Result<Vec<String>, Error> {
    Ok(orders::sequence(
        &orders::cancel(run, client, order_id, WAIT).await?,
    ))
}

/// Places one order and, when TWS holds it, takes it through the round.
async fn take(
    run: &Run,
    client: &Client,
    updates: &Updates,
    operator: &mut Operator,
    number: usize,
    round: &Round,
) -> Result<(Seen, Hold, Vec<String>), Error> {
    let mut seen = Seen::default();
    let (contract, mut order) = far_limit(true);
    order.total_quantity = QUANTITY;
    order.order_ref = orders::unique_ref();
    let id = client.next_order_id();
    let placed = Instant::now();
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
    let hold = hold_of(&states, &codes);
    seen.held = hold == Hold::Held;
    let mut evidence = vec![format!(
        "order {id}: listed at once {early:?}; codes {codes:?}; TWS: {hold:?}"
    )];
    if !seen.held {
        cancel(run, client, id).await?;
        return Ok((seen, hold, evidence));
    }

    let from = Instant::now();
    seen.first_cancel = cancel(run, client, id).await?;
    // TWS does not know an order it refused without saying so, and answers its cancel 10147
    if !seen.first_cancel.iter().any(|s| s == "ApiCancelled") {
        seen.held = false;
        evidence.push(format!("first cancel: {:?}", seen.first_cancel));
        operator.ask(&cleanup(), &[]).await;
        return Ok((seen, Hold::NotCancelled, evidence));
    }
    seen.cancel_perm_id = updates
        .states(id, placed)
        .iter()
        .map(|(_, perm_id)| *perm_id)
        .find(|p| *p != 0)
        .unwrap_or(0);
    let again = Instant::now();
    seen.second_cancel = cancel(run, client, id).await?;
    evidence.push(format!(
        "first cancel: {:?}; second, {} s later: {:?}",
        seen.first_cancel,
        again.duration_since(from).as_secs(),
        seen.second_cancel
    ));
    seen.later = listed(run, client, id, &order.order_ref).await?;

    let cancels = format!(
        "{:?}, then {:?} to a second cancel",
        seen.first_cancel, seen.second_cancel
    );
    let asked = question(number, round, &format!("order {id}"), &cancels);
    seen.answer = operator.ask(&asked, &ANSWERS).await.unwrap_or_default();
    run.line("step", "watching for 2 minutes; there is nothing to do");
    let watched = Instant::now();
    while watched.elapsed() < WATCH {
        tokio::time::sleep(Duration::from_secs(15)).await;
        seen.later
            .extend(listed(run, client, id, &order.order_ref).await?);
    }
    seen.later.extend(updates.states(id, from));
    seen.later.sort();
    seen.later.dedup();
    evidence.push(format!(
        "you answered {:?}; statuses and permanent ids after the first cancel: {:?}",
        seen.answer, seen.later
    ));
    evidence.push(format!(
        "cleanup cancel: {:?}",
        cancel(run, client, id).await?
    ));
    // A held order shows in no listing, so only the person can see that it is gone.
    operator.ask(&cleanup(), &[]).await;
    Ok((seen, hold, evidence))
}

/// What to change in TWS when it did not hold an order.
fn advice(hold: &Hold) -> &'static str {
    match hold {
        Hold::Held => "",
        Hold::Sent => "TWS sent the order instead of holding it: check both settings, and click nothing before the probe asks",
        Hold::Refused(codes) if codes.contains(&163) => "TWS refused the order for its price (163): set Percentage to 0 in the same Precautionary Settings panel",
        Hold::Refused(_) => "TWS refused the order instead of holding it: see the codes above",
        Hold::NotCancelled => "TWS did not answer the cancel with ApiCancelled, so it did not hold the order: see the answer above",
    }
}

pub async fn run(run: Run, args: Args) -> Outcome {
    for line in SETTINGS {
        run.raw(line);
    }
    if args.has(REHEARSE) {
        return Ok(rehearse(&run).await);
    }
    if !std::io::stdin().is_terminal() || net::unattended() {
        return Ok(unreached("no terminal: a person has to act in TWS"));
    }
    let client = tws::connect(&run, CLIENT).await?;
    let updates = Updates::watch(&run, &client, "client").await?;
    let mut operator = Operator::spawn(&run);
    if operator
        .ask(
            "Set the settings above, close any open TWS window, and click nothing in TWS until asked. Then press Enter: the probe places the first order.",
            &[],
        )
        .await
        .is_none()
    {
        client.disconnect().await;
        return Ok(unreached("the input ended"));
    }
    let mut rounds = Vec::new();
    let mut findings = Vec::new();
    let mut why = "not run";
    for (number, round) in (1..).zip(&ROUNDS) {
        let (seen, hold, evidence) =
            take(&run, &client, &updates, &mut operator, number, round).await?;
        findings.push(Finding::new(claim(round), not_sent(&seen, round), evidence));
        let unanswered = seen.answer.is_empty();
        rounds.push(seen);
        if hold == Hold::Held {
            if unanswered {
                why = "not run: the input ended";
                break;
            }
            continue;
        }
        run.line("step", advice(&hold));
        // The first order shows whether the settings work, before the person has to act
        if number == 1 {
            run.line("step", "stopping: run the probe again after that change");
            why = "not run: TWS did not hold the first order";
            break;
        }
    }
    findings.extend(
        ROUNDS[rounds.len()..]
            .iter()
            .map(|round| Finding::not_observed(claim(round), why)),
    );
    let answers = rounds
        .iter()
        .map(|s| format!("{:?}", s.second_cancel))
        .collect();
    findings.push(Finding::new(SECOND, second_cancel(&rounds), answers));
    run.line("step", RESTORE);
    client.disconnect().await;
    Ok(findings)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(held: bool, first: &str, cancel_perm_id: i64, answer: &str) -> Seen {
        Seen {
            held,
            first_cancel: vec![first.into()],
            cancel_perm_id,
            second_cancel: vec!["10147".into()],
            answer: answer.into(),
            later: Vec::new(),
        }
    }

    fn states(rows: &[(&str, i64)]) -> Vec<(String, i64)> {
        rows.iter()
            .map(|(status, perm_id)| ((*status).into(), *perm_id))
            .collect()
    }

    #[test]
    fn verdict_that_tws_did_not_send_the_order() {
        let case = |held, first, perm_id, later: &[(&str, i64)]| {
            let mut seen = seen(held, first, perm_id, "t");
            seen.later = states(later);
            not_sent(&seen, &ROUNDS[0])
        };
        let quiet = [("ApiCancelled", 0), ("ApiPending", 0)];
        assert_eq!(case(true, "ApiCancelled", 0, &[]), Verdict::Confirmed);
        assert_eq!(case(true, "ApiCancelled", 0, &quiet), Verdict::Confirmed);
        assert_eq!(
            case(true, "ApiCancelled", 0, &[("Submitted", 0)]),
            Verdict::Refuted
        );
        assert_eq!(
            case(true, "ApiCancelled", 0, &[("Filled", 0)]),
            Verdict::Refuted
        );
        assert_eq!(
            case(true, "ApiCancelled", 0, &[("Cancelled", 7)]),
            Verdict::Refuted
        );
        assert_eq!(case(false, "ApiCancelled", 0, &[]), Verdict::NotObserved);
        assert_eq!(case(true, "Cancelled", 0, &[]), Verdict::NotObserved);
        assert_eq!(case(true, "ApiCancelled", 7, &[]), Verdict::NotObserved);
    }

    #[test]
    fn a_round_counts_only_the_action_it_asks_for() {
        let cases = [
            (0, "t", Verdict::Confirmed),
            (0, "c", Verdict::NotObserved),
            (0, "g", Verdict::NotObserved),
            (1, "c", Verdict::Confirmed),
            (1, "t", Verdict::NotObserved),
            (2, "n", Verdict::Confirmed),
            (2, "g", Verdict::Confirmed),
            (2, "t", Verdict::NotObserved),
            (2, "", Verdict::NotObserved),
        ];
        for (round, answer, expected) in cases {
            let seen = seen(true, "ApiCancelled", 0, answer);
            assert_eq!(
                not_sent(&seen, &ROUNDS[round]),
                expected,
                "{round} {answer}"
            );
        }
    }

    #[test]
    fn a_new_order_is_held_until_tws_shows_it_sent_or_refused() {
        assert_eq!(hold_of(&[], &[]), Hold::Held);
        assert_eq!(hold_of(&states(&[("ApiPending", 0)]), &[383]), Hold::Held);
        assert_eq!(hold_of(&states(&[("PreSubmitted", 0)]), &[]), Hold::Sent);
        assert_eq!(hold_of(&states(&[("PendingSubmit", 7)]), &[]), Hold::Sent);
        assert_eq!(hold_of(&[], &[399, 163]), Hold::Refused(vec![163]));
        assert_eq!(
            hold_of(&states(&[("Inactive", 0)]), &[]),
            Hold::Refused(vec![])
        );
    }

    #[test]
    fn verdict_of_the_second_cancel() {
        let rounds = |answers: [&str; 3]| {
            answers.map(|answer| {
                let mut seen = seen(true, "ApiCancelled", 0, "n");
                seen.second_cancel = vec![answer.into()];
                seen
            })
        };
        assert_eq!(
            second_cancel(&rounds(["10147", "10147", "10147"])),
            Verdict::Confirmed
        );
        assert_eq!(
            second_cancel(&rounds(["10147", "10148", "10147"])),
            Verdict::Refuted
        );
        assert_eq!(
            second_cancel(&rounds(["10147", "10147", "10147"])[..2]),
            Verdict::NotObserved
        );
        assert_eq!(second_cancel(&[]), Verdict::NotObserved);
    }
}
