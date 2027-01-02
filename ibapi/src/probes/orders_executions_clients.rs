//! Whose executions and commission reports an executions request returns, for the client that is
//! the Master API client and for one that is not.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use ibapi::Error;
use ibapi::contracts::SecurityType;
use ibapi::orders::{ExecutionFilter, Executions};
use ibapi::subscriptions::SubscriptionItem;

use super::Outcome;
use crate::orders::next_before;
use crate::probe::{Args, Need, NOTHING, Probe};
use crate::run::Run;
use crate::tws;
use crate::verdict::{Finding, Verdict};

const READER: i32 = 933;
const LIMIT: Duration = Duration::from_secs(30);
/// TWS can leave a request for more days unanswered, so the longest range comes first.
const DAYS: [i32; 4] = [7, 4, 2, 0];

pub const PROBE: Probe = Probe {
    name: "orders_executions_clients",
    question: "Does an executions request return other clients' executions with their commission reports, also to a client that is not the master?",
    steps: &[
        "read the Master API client ID from the TWS settings",
        "request the executions as a client that is not the master and placed none of them",
        "request the same as the master client, and compare",
    ],
    expected: "both replies hold the executions of every client, and each execution of a single instrument has its commission report",
    places: NOTHING,
    duration: "a few seconds, or up to 4 minutes when TWS leaves requests unanswered",
    needs: Need::Nothing,
    options: &[],
    clients: &[READER],
};

const ALL_CLIENTS: &str =
    "An executions request returns other clients' executions to a client that is not the master";
const COMMISSIONS: &str = "Each of them, other than a combo's own, comes with its commission report";
const SAME: &str = "The master client gets the same executions and commission reports";

/// One execution: the client that placed its order, and whether its commission report came.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Row {
    client: i32,
    is_combo: bool,
    has_report: bool,
}

type Rows = BTreeMap<String, Row>;

/// The executions of `days`, or `None` when TWS did not end the reply.
async fn read(run: &Run, client: &ibapi::Client, days: i32) -> Result<Option<Rows>, Error> {
    let filter = ExecutionFilter {
        last_n_days: days,
        ..Default::default()
    };
    let started = Instant::now();
    let mut stream = client.executions(filter).await?;
    let mut rows = Rows::new();
    let mut reports = Vec::new();

    while let Some(item) = next_before(&mut stream, started + LIMIT).await {
        match item? {
            SubscriptionItem::Data(Executions::ExecutionData(data)) => {
                let row = Row {
                    client: data.execution.client_id,
                    is_combo: data.contract.security_type == Some(SecurityType::Spread),
                    has_report: false,
                };
                rows.insert(data.execution.execution_id, row);
            }
            SubscriptionItem::Data(Executions::CommissionAndFeesReport(report)) => {
                reports.push(report.execution_id);
            }
            SubscriptionItem::Notice(n) => run.line("executions", crate::notices::describe(&n)),
            SubscriptionItem::Gap(gap) => run.line("executions", format!("gap {gap:?}")),
        }
    }
    let ended = started.elapsed() < LIMIT;

    for id in reports {
        if let Some(row) = rows.get_mut(&id) {
            row.has_report = true;
        }
    }
    run.line(
        "executions",
        format!(
            "client {}, last_n_days {days}: {}, ended: {ended}",
            client.client_id(),
            summary(&rows)
        ),
    );
    Ok(ended.then_some(rows))
}

/// Executions and commission reports for each client that placed the orders.
fn summary(rows: &Rows) -> String {
    let mut clients = BTreeMap::<i32, [usize; 3]>::new();
    for row in rows.values() {
        let counts = clients.entry(row.client).or_default();
        counts[0] += 1;
        counts[1] += usize::from(row.has_report);
        counts[2] += usize::from(row.is_combo);
    }
    let parts: Vec<_> = clients
        .iter()
        .map(|(client, [rows, reports, combos])| {
            format!("client {client}: {rows} executions ({combos} of combos), {reports} reports")
        })
        .collect();
    format!("{} executions [{}]", rows.len(), parts.join("; "))
}

/// The verdicts of [`ALL_CLIENTS`], [`COMMISSIONS`], and [`SAME`].
fn judge(other: &Rows, master: &Rows) -> [Verdict; 3] {
    let singles = || other.values().filter(|row| !row.is_combo);
    [
        Verdict::judge(!other.is_empty(), other.is_empty() && !master.is_empty()),
        Verdict::judge(
            singles().next().is_some() && singles().all(|row| row.has_report),
            singles().any(|row| !row.has_report),
        ),
        Verdict::judge(!master.is_empty() && master == other, master != other),
    ]
}

pub async fn run(run: Run, _args: Args) -> Outcome {
    let reader = tws::connect(&run, READER).await?;
    let (master_id, _) = tws::api_settings(&reader).await?;
    run.line("tws", format!("Master API client ID: {master_id:?}"));
    let mut found = None;

    for days in DAYS {
        match read(&run, &reader, days).await? {
            Some(rows) if !rows.is_empty() => {
                found = Some((days, rows));
                break;
            }
            _ => {}
        }
    }
    reader.disconnect().await;
    let Some((days, other)) = found else {
        let why = "TWS ended no reply that holds an execution: run it on a day with trades of another client";
        return Ok([ALL_CLIENTS, COMMISSIONS, SAME]
            .map(|claim| Finding::not_observed(claim, why))
            .into());
    };
    let Some(master_id) = master_id.filter(|id| *id != READER) else {
        let [clients, commissions, _] = judge(&other, &other);
        let why = "set a Master API client ID in TWS under Global Configuration > API > Settings";
        return Ok(vec![
            Finding::new(ALL_CLIENTS, clients, vec![summary(&other)]),
            Finding::new(COMMISSIONS, commissions, vec![summary(&other)]),
            Finding::not_observed(SAME, why),
        ]);
    };
    let client = tws::connect_listener(&run, master_id).await?;
    let master = read(&run, &client, days).await?;
    client.disconnect().await;
    let Some(master) = master else {
        let [clients, commissions, _] = judge(&other, &other);
        return Ok(vec![
            Finding::new(ALL_CLIENTS, clients, vec![summary(&other)]),
            Finding::new(COMMISSIONS, commissions, vec![summary(&other)]),
            Finding::not_observed(SAME, "TWS did not end the master client's reply"),
        ]);
    };
    let [clients, commissions, same] = judge(&other, &master);
    Ok(vec![
        Finding::new(ALL_CLIENTS, clients, vec![summary(&other)]),
        Finding::new(COMMISSIONS, commissions, vec![summary(&other)]),
        Finding::new(
            SAME,
            same,
            vec![format!("master client {master_id}: {}", summary(&master))],
        ),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use Verdict::{Confirmed, NotObserved, Refuted};

    fn rows(entries: &[(&str, bool, bool)]) -> Rows {
        entries
            .iter()
            .map(|(id, is_combo, has_report)| {
                let row = Row {
                    client: 926,
                    is_combo: *is_combo,
                    has_report: *has_report,
                };
                ((*id).to_string(), row)
            })
            .collect()
    }

    #[test]
    fn a_full_reply_confirms_every_claim() {
        let all = rows(&[("1", false, true), ("2", true, false)]);
        assert_eq!(judge(&all, &all), [Confirmed; 3]);
    }

    #[test]
    fn what_refutes_each_claim() {
        let master = rows(&[("1", false, true)]);
        assert_eq!(
            judge(&Rows::new(), &master),
            [Refuted, NotObserved, Refuted]
        );
        assert_eq!(
            judge(&rows(&[("1", false, false)]), &master),
            [Confirmed, Refuted, Refuted]
        );
    }

    #[test]
    fn no_execution_shows_nothing() {
        assert_eq!(judge(&Rows::new(), &Rows::new()), [NotObserved; 3]);
    }
}
