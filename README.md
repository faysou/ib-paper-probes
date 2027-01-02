# Interactive Brokers Paper Probes

Programs that show how TWS behaves, and how [rust-ibapi](https://github.com/wboayue/rust-ibapi)
and the [NautilusTrader](https://github.com/nautechsystems/nautilus_trader) Interactive Brokers
adapter behave on it. With a paper account you can run them and compare your results with ours.

> [!WARNING]
> These programs place real orders on your paper account, and some cut your network or ask you to
> restart TWS. They refuse the live ports 7496 and 4001, and stop before any order unless TWS
> manages exactly the account in `TWS_ACCOUNT`, which starts with `DU`. Read what a probe places
> before you run it.

## Run one probe in five minutes

You need [Rust](https://rustup.rs) and paper TWS or IB Gateway with the API enabled, logged in on
port 7497 (TWS) or 4002 (Gateway).

```bash
git clone https://github.com/faysou/ib-paper-probes
cd ib-paper-probes/ibapi
read -rs TWS_ACCOUNT && export TWS_ACCOUNT
cargo run -- run orders_held
```

The `read` line takes your paper account code without showing it. Set `TWS_PORT=4002` for Gateway.
The probe prints its question, steps, expected answer, and what it places, then ends with one
`VERDICT:` line. To see every probe, run `cargo run -- list`.

## Read a verdict

| Verdict        | Meaning                                                                       |
| -------------- | ----------------------------------------------------------------------------- |
| `CONFIRMED`    | Each expected behavior was seen                                               |
| `REFUTED`      | At least one behavior differs from the expected answer                        |
| `NOT OBSERVED` | The run did not produce the case, such as no fill or no cut; it is not a pass |

A verdict describes one run on one TWS version, one library version, and one market state.

## Probes

The parts have their own guides and results:

- [ibapi/](ibapi/README.md): TWS and rust-ibapi. [Results](ibapi/RESULTS.md).
- [nautilus/](nautilus/README.md): the NautilusTrader adapter, as paper scenarios and outage
  probes. [Results](nautilus/RESULTS.md).

### TWS and rust-ibapi

`cargo run -- list` in `ibapi/` shows what each probe places, how long it takes, and its options.

| Probe                             | Needs           | What it shows                                           |
| --------------------------------- | --------------- | ------------------------------------------------------- |
| `account_updates_second_request`  | TWS             | A second account-updates subscription                   |
| `positions_cancel_and_outage`     | TWS             | `cancelPositions`, and positions during an outage       |
| `orders_held`                     | TWS             | Held orders (`transmit` false)                          |
| `orders_held_linked`              | TWS             | Held linked orders, and a refused stop                  |
| `orders_cancel_refusals`          | TWS             | The codes that refuse a cancel                          |
| `orders_listings`                 | TWS             | Order lists after a cancel and when requests overlap    |
| `orders_modify_refused`           | TWS             | An order after TWS refuses its modify                   |
| `orders_executions_clients`       | TWS             | Whose executions and commissions a request returns      |
| `orders_executions_days`          | TWS             | Whether TWS ends an executions reply for past days      |
| `orders_executions_time_filter`   | TWS             | What the execution time filter cuts off                 |
| `orders_whatif`                   | TWS             | What-if orders and their order IDs                      |
| `orders_cancel_fill_race`         | FX open         | A cancel that races a fill                              |
| `orders_combo_fills`              | CME open        | Fills of a futures calendar spread                      |
| `contracts_price_units`           | LSE open        | Price units of a stock quoted in pence                  |
| `market_data_historical_ticks`    | TWS             | Historical tick counts, boundaries, and pages           |
| `positions_during_fill`           | CME open        | Positions compared with executions during fills         |
| `market_data_one_second_bars`     | TWS             | A long range of one-second bars                         |
| `market_data_bar_ends_tick_limit` | FX open         | Bars at a request's end, and a refused tick request     |
| `market_data_open_bar_joined`     | FX open         | The first bar of a request sent while it is open        |
| `market_data_fractional_trades`   | US stocks open  | Fractional trade sizes in `Last` and `AllLast`          |
| `farm_hmds_inactive`              | TWS             | When the historical data farm reports inactive          |
| `link_short_cut`                  | network cut     | A cut shorter than TWS's loss detection                 |
| `link_long_outage`                | network cut     | 1101 or 1102 after a long outage, and open streams      |
| `link_session_during_outage`      | network cut     | Connecting while TWS has lost its link to IB            |
| `orders_pending_1104`             | network cut     | Orders sent during an outage, and the 1104 pending list |
| `orders_listing_held_reply`       | network cut     | Order lists requested during an outage                  |
| `connect_restart_refusal`         | TWS restart     | New connections across a TWS restart                    |
| `orders_api_hold`                 | a person at TWS | An API order held until a TWS window is answered        |
| `orders_master_client`            | FX open         | Who receives another client's live execution            |

### NautilusTrader adapter

`python3 run.py list` in `nautilus/` shows every probe:

- **Scenarios**: `order_life`, `bracket_accepted`, `bracket_refused`, `bracket_entry_filled`,
  `bracket_strategy_cancel`, `account_equity`, `bars_history`, `restart_recovery`,
  `finished_while_disconnected`, `shared_reference`, `shared_reference_live_fill`,
  `fill_during_start`, `combo_fill_while_down`, `held_order`, and `leftovers`.
- **Outage probes**: `outage-` followed by `dry`, `short`, `long`, `long20`, `cuts-long`,
  `restart`, `restart-short`, `all`, or `listings`.

## Runs that need a person

[`orders_api_hold`](ibapi/README.md#held-api-orders) needs a person at TWS, who changes one
setting, restarts TWS, and answers a window:

```bash
cd ibapi
cargo run -- run orders_api_hold --rehearse
cargo run -- run orders_api_hold
```

The first run goes through the prompts and places no order. The NautilusTrader scenario
[`held_order`](nautilus/README.md#held-order) needs a TWS setting changed before and after it. The
outage probes that cut the network or restart TWS ask for their own confirmation; see
[outage probes](nautilus/outage/README.md).

## Test a change

Use these probes to check an adapter change, a new TWS version, or a new rust-ibapi version.

| What changed                       | What to run                                                                                                          |
| ---------------------------------- | -------------------------------------------------------------------------------------------------------------------- |
| Adapter: orders or brackets        | `order_life`, the four `bracket_*` scenarios, `restart_recovery`, the two `shared_reference*` scenarios              |
| Adapter: startup reconciliation    | `fill_during_start`, `combo_fill_while_down`, `restart_recovery`, the two `shared_reference*` scenarios              |
| Adapter: held orders               | `held_order`, after a TWS setting                                                                                    |
| Adapter: account or portfolio      | `account_equity`, then `order_life`                                                                                  |
| Adapter: market or historical data | `bars_history`, then `outage-dry`                                                                                    |
| Adapter: connection or recovery    | `finished_while_disconnected`, `outage-dry`, `outage-short`, and `outage-restart-short`                              |
| New TWS version                    | Every `ibapi` probe and every scenario, then `outage-restart-short`                                                  |
| New rust-ibapi version             | Every `ibapi` probe with the new version pinned in `ibapi/Cargo.toml`, then the scenarios if the adapter moves to it |

Finish with `leftovers` in `nautilus/` and `cargo run -- orders` in `ibapi/`.

For an adapter change, rebuild the extension with `make build-debug` in your checkout, and the
observer with `nautilus/build.sh`. Then run the scenarios with `NAUTILUS_CHECKOUT` set to it.

**A `REFUTED` verdict** means that the behavior differs from the recorded expectation. It does not
say which side changed:

1. Run the probe again on the old version, on the same day and in the same market hours.
1. If the old version is `CONFIRMED`, the change under test caused the difference. Fix the change,
   or record the new behavior with its date and versions.
1. If the old version is also `REFUTED`, TWS or the market state changed. Compare the date in the
   part's results with yours, and report the difference.

For what TWS does on the wire, see rust-ibapi's
[wire facts](https://github.com/wboayue/rust-ibapi/tree/main/docs/wire-facts). For its live tests,
see [integration](https://github.com/wboayue/rust-ibapi/tree/main/integration).

## Checks

`scripts/check.sh` runs the offline checks on Linux or macOS: format, lint, build, unit and replay
tests, and a scan for private values. It needs no TWS. CI runs it on Linux on every push, and runs
`scripts/check_outage.sh` on macOS, where the outage tool runs. Before you publish your own results,
run `scripts/check_private.sh`: set `TWS_ACCOUNT`, `TWS_LOGIN`, and one private value per line in
`PRIVATE_VALUES`.

## License

[MIT](LICENSE).
