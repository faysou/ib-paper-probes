//! The probe registry.

use std::future::Future;
use std::pin::Pin;

use crate::probe::{Args, Probe};
use crate::run::Run;
use crate::verdict::Finding;

pub type Outcome = Result<Vec<Finding>, ibapi::Error>;

/// Starts a probe.
pub type Runner = fn(Run, Args) -> Pin<Box<dyn Future<Output = Outcome>>>;

pub struct Entry {
    pub head: &'static Probe,
    pub run: Runner,
}

macro_rules! registry {
    ($($module:ident),* $(,)?) => {
        $(mod $module;)*

        /// Every probe, in the order `list` shows them.
        pub fn all() -> Vec<Entry> {
            vec![$(Entry { head: &$module::PROBE, run: |run, args| Box::pin($module::run(run, args)) }),*]
        }

        #[cfg(test)]
        const MODULES: &[&str] = &[$(stringify!($module)),*];
    };
}

registry!(
    account_updates_second_request,
    positions_cancel_and_outage,
    positions_during_fill,
    orders_held,
    orders_held_linked,
    orders_cancel_refusals,
    orders_master_client,
    orders_listings,
    orders_modify_refused,
    orders_executions_clients,
    orders_executions_days,
    orders_executions_time_filter,
    orders_whatif,
    orders_cancel_fill_race,
    orders_combo_fills,
    contracts_price_units,
    market_data_historical_ticks,
    market_data_one_second_bars,
    market_data_bar_ends_tick_limit,
    market_data_open_bar_joined,
    market_data_fractional_trades,
    farm_hmds_inactive,
    link_short_cut,
    link_long_outage,
    link_session_during_outage,
    orders_pending_1104,
    orders_listing_held_reply,
    connect_restart_refusal,
    orders_api_hold,
);

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::tws::CLIENT_IDS;

    #[test]
    fn heads_are_complete() {
        for (entry, module) in all().iter().zip(MODULES) {
            let head = entry.head;
            assert_eq!(head.name, *module);
            for text in [head.question, head.expected, head.places, head.duration] {
                assert!(!text.is_empty(), "{module}");
            }
            assert!(
                !head.steps.is_empty() && head.steps.iter().all(|s| !s.is_empty()),
                "{module}"
            );
            assert!(
                head.options
                    .iter()
                    .all(|(flag, what)| flag.starts_with("--") && !what.is_empty()),
                "{module}"
            );
        }
    }

    #[test]
    fn names_and_client_ids_are_unique() {
        let entries = all();
        let names: HashSet<&str> = entries.iter().map(|e| e.head.name).collect();
        assert_eq!(names.len(), entries.len());
        let ids: Vec<i32> = entries
            .iter()
            .flat_map(|e| e.head.clients.iter().copied())
            .collect();
        assert_eq!(ids.iter().collect::<HashSet<_>>().len(), ids.len());
        assert!(entries.iter().all(|e| !e.head.clients.is_empty()));
        assert!(ids.iter().all(|id| CLIENT_IDS.contains(id)));
    }
}
