# NautilusTrader Results

All results: TWS 10.54 (server version 228) on a paper account, NautilusTrader 0.72.0 with
unreleased Interactive Brokers adapter changes, and rust-ibapi 6.3.0.

## Scenarios

| Scenario                      | Question                                                            | Verdict      | Date       |
| ----------------------------- | ------------------------------------------------------------------- | ------------ | ---------- |
| `order_life`                  | Accept, modify, cancel, and fill reach node and TWS                 | CONFIRMED    | 2026-12-31 |
| `bracket_accepted`            | A good bracket stays linked, with and without an entry fill         | CONFIRMED    | 2026-12-31 |
| `bracket_refused`             | A refused stop or take profit ends the whole bracket                | CONFIRMED    | 2026-12-31 |
| `bracket_entry_filled`        | A refused stop when the entry fills before the cancel               | CONFIRMED    | 2026-12-31 |
| `bracket_strategy_cancel`     | A strategy cancel that races its own submit                         | CONFIRMED    | 2026-12-31 |
| `account_equity`              | Cash per currency and equity match TWS                              | CONFIRMED    | 2026-12-30 |
| `bars_history`                | Live one-minute bars equal the history download                     | CONFIRMED    | 2026-12-29 |
| `restart_recovery`            | A restarted node takes back its working order                       | CONFIRMED    | 2026-12-31 |
| `finished_while_disconnected` | An order that ends while the node is disconnected, then cancelled   | CONFIRMED    | 2026-12-31 |
| `shared_reference`            | A node start meets two orders of another client with one `orderRef` | CONFIRMED    | 2026-12-31 |
| `shared_reference_live_fill`  | Another client's fill carries a node order's ID as `orderRef`       | NOT OBSERVED | 2026-12-29 |
| `fill_during_start`           | A fill that arrives between two of the node's startup reads         | CONFIRMED    | 2026-12-30 |
| `combo_fill_while_down`       | A calendar spread that fills while the node is down                 | CONFIRMED    | 2026-12-30 |
| `history_at_start`            | A start and a restart book each past execution exactly once         | CONFIRMED    | 2027-01-02 |
| `held_order`                  | An order that TWS holds behind an order precaution                  | CONFIRMED    | 2026-12-30 |
| `startup_chains`              | A node loads the chain of a contract configured by its ID           | CONFIRMED    | 2027-01-02 |
| `leftovers`                   | No order is left open                                               | CONFIRMED    | 2026-12-31 |

- **`finished_while_disconnected`**: the node cancels with `cancel_all_orders`, which sends the
  order ID. `cancel_order` of an order that had finished was denied by the adapter
  (`Cannot resolve PERM-...`) and did not reach TWS. TWS answered 10147 to the cancel sent 19 s and
  56 s after the end; 6 s after it, it answered 10148, and the adapter's order recovery ended the
  order.
- **`shared_reference`**: the node reads the open orders of every client
  (`fetch_all_open_orders`). Without that, it shows only the filled order, named by the reference.
- **`shared_reference_live_fill`**: the node got no live fill of the other client, so the case was
  not reached. TWS reported 949 as its Master API client ID and sent the fill to that client, and
  rust-ibapi 6.3.0 passes another client's live execution to no subscription. See
  `orders_master_client` in the [library results](../ibapi/RESULTS.md).
- **`startup_chains`**: five MES months, 996 SPY options, and 1,016 MES options, as many per expiry as
  TWS listed. A first SPY run stopped at a connection limit of 90 s, and later ones took under 40 s;
  the scenario now allows 400 s. The MES options took about
  80 s per client while the adapter asked for each option list once per futures month, and take about
  20 s since it asks once.
- **`startup_chains` on 2027-01-02**, a Saturday, with the extension built from `437cb80dd1`: the
  five MES months and 502 MES options matched, and `stock_options` loaded no option. TWS did not
  answer the data client's request for the SPY options within 60 s, and the node started without
  them, with a warning. It answered the execution client's same request 2 s later. The case alone,
  repeated, was `CONFIRMED` with 322 options, and so were all three cases later that day, with the
  extension built from `db9e96417e`. In each of the three starts of the first run, the node
  published the two stocks that the account holds and no configuration names, once each, and made one
  position of each, as TWS holds them.

## Past executions

`history_at_start` on 2027-01-02, a Saturday, with the extension built from `437cb80dd1`:

- **Default, 6 days back**: nothing observed. TWS sent 208 executions and no end, and listed no execution of the
  current UTC day, so no node started.
- **`HISTORY_DAYS=2`**: `CONFIRMED`. TWS listed 66 EUR/USD executions of 2026-12-31 and no order, since it
  no longer listed the orders of that day. The node dropped the 66 fills for lack of an order, as the guide documents, and
  held both stock positions as TWS does. The restart changed nothing. The same with the extension built
  from `db9e96417e`. The table shows this run.
- **`HISTORY_DAYS=3`**: the node did not start. TWS refused the executions request with error 322, and the
  adapter fails a start whose lookback it cannot read, as its guide says.

No execution of an order that TWS still lists has been compared yet: that needs a day with trades.
`new_instrument_fill` has not run yet: it needs CME open.

To check the scenario's node path, both of its starts ran once with no execution listed, which the
scenario itself does not do. The node held both stock positions, each from one fill that the engine
made up from the position report, and the restart changed no fill, position, or realized PnL.

## Fills during a start and while the node is down

The adapter counts these fills once since 2026-12-30. The runs with those changes:

| Scenario and case                              | Verdict   | Node after the start                                      |
| ---------------------------------------------- | --------- | --------------------------------------------------------- |
| `fill_during_start`, all nine cases            | CONFIRMED | Position, order quantity, and trade IDs match TWS         |
| `combo_fill_while_down` `filled_while_down`    | CONFIRMED | Real leg fills of the strategy, with commission           |
| `combo_fill_while_down` `live_leg_then_down`   | CONFIRMED | The same, beside the live fills                           |
| `combo_fill_while_down` `leg_after_round_trip` | CONFIRMED | Same positions, entry price, and realized PnL as before   |

- **`node_after_positions`** stopped once, when TWS lost its link to IB for some seconds and the two
  orders got no answer. It passed when repeated.
- **`leg_after_round_trip`** found a fault in an earlier build of these changes. Its second start
  applied fills of closed trades again and was refused: `position recovery did not restore the
  reported average entry price`. A restarted node can still add orders and fills of another client
  to its cache as history, without a change to the position.
- **`eurusd_lookback`** has a lookback of one hour, so it needs a start more than an hour after
  midnight UTC. A lookback that reaches an earlier day failed while TWS did not list those days.

### Without the adapter changes

These runs used an adapter build without the changes for fills during a start, for combo leg fills
made while the node is down, and for held orders.

Two full runs of `fill_during_start` give the same verdicts. `other_before_completed` ran in the
second one and once on its own:

| Case                     | Verdict      | Node after the start                                              |
| ------------------------ | ------------ | ----------------------------------------------------------------- |
| `node_before_positions`  | CONFIRMED    | Matches TWS                                                       |
| `node_after_positions`   | REFUTED      | Position 1, TWS 2: a synthetic `SELL 1` reverses the real fill    |
| `node_before_completed`  | REFUTED      | Position 1, TWS 2: a synthetic `SELL 1` reverses the real fill    |
| `node_after_reads`       | CONFIRMED    | Matches TWS                                                       |
| `other_before_positions` | CONFIRMED    | Matches TWS                                                       |
| `other_after_positions`  | REFUTED      | Position 1, TWS 2: a synthetic `BUY 1` beside both real fills     |
| `other_before_completed` | REFUTED      | Position 1, TWS 2: the fill during the start is missing           |
| `combo_before_positions` | REFUTED      | Legs 2 and -2, TWS 1 and -1: synthetic fills repeat the real ones |
| `eurusd_lookback`        | NOT OBSERVED | The node does not start: error 322 on the executions request      |

Three runs of `combo_fill_while_down`, with a persisted cache, give the same verdicts:

| Case                 | Verdict | Node after the restart                                                      |
| -------------------- | ------- | --------------------------------------------------------------------------- |
| `filled_while_down`  | REFUTED | Synthetic leg fills of `EXTERNAL`, without TWS trade ID or commission       |
| `live_leg_then_down` | REFUTED | The live fills stay; the fills made while down are synthetic, of `EXTERNAL` |

- **Positions**: in `combo_fill_while_down`, the leg positions have the quantities that TWS has. The
  spread order is `FILLED`, and a second restart changes nothing.
- **Executions request**: in the later runs, TWS did not answer the 7-day executions request that
  the adapter sends on connect for combo instruments. The start waits 30 s and warns. With a
  reconciliation lookback of one day, TWS then refuses the next executions request with error 322,
  and the node does not start. The probe `orders_executions_days` shows it without the adapter: TWS
  sent the executions of the current day and no end for any request of 1 to 7 days, and ended a
  request without days in 10 ms. A request with a start time drew error 322 at once.
  In the morning of the same day a 7-day request had ended and returned the executions of the day
  before. In the same TWS session, soon after midnight UTC,
  requests of 2 to 5 days ended in under a second. The next ones of 6 and 7 days did not end, and a
  minute later none of 2 to 7 days did. After a restart of TWS, none of 1 to 7 days ended. The cause is
  not known. The current day of a request starts at midnight UTC.
- **Cached external orders**: a restarted node with a persisted cache logs
  `Failed to add external order to cache` for orders that the cache already holds.
- **Not observed**: another client's live fill, which rust-ibapi 6.3.0 passes to no subscription,
  and a position reply that lags an execution, which the relay cannot force.
- **`held_order`**: TWS answered error 354 and held the order. The adapter canceled it and rejected it
  with TWS's text, and no order stayed open. Error 383, of a size limit, was not run.

## Outage probes

One `restart-short` run with `FILL_DURING_CUT=1` on 2026-12-29: a TWS restart and a 2-minute
network cut. It ran before the adapter's latest changes to bars across an outage and to an order
that IB refuses while TWS has lost its link.

| Check                              | Restart      | 2-minute cut |
| ---------------------------------- | ------------ | ------------ |
| Quotes after restore               | PASS         | PASS         |
| 5-second bars after cut            | NOT OBSERVED | PASS         |
| Minute bars after outage           | PASS         | FAIL         |
| Keep-up-to-date bars               | NOT OBSERVED | NOT OBSERVED |
| Cancel after 10182                 | NOT OBSERVED | NOT OBSERVED |
| API socket restart                 | PASS         | NOT OBSERVED |
| Orders across cut                  | NOT OBSERVED | HELD         |
| Acceptance timing                  | PASS         | INCONCLUSIVE |
| Shutdown cancels                   | PASS         | INCONCLUSIVE |
| Historical ticks across cut        | NOT OBSERVED | NOT OBSERVED |
| Account summary across cut         | NOT OBSERVED | PASS         |
| Fill commission sequence           | PASS         | PASS         |
| Cash per currency                  | PASS         | PASS         |
| Equity across restart              | PASS         |              |
| Fills across restart               | PASS         |              |
| Fill during cut                    |              | PASS         |
| Order recovered after link restore |              | PASS         |
| Cash and position after fills      | PASS         | PASS         |

- **Minute bars after outage**: one of seven closes was published with a low of 1.06690, and the
  download gave 1.06685.
- **Orders across cut**: an order sent 30 seconds after TWS lost its link stayed `ApiPending` in
  TWS. The run ended with an error for that order, after it recorded both phases.

With the latest adapter changes, on 2026-12-29:

| Run                            | Verdict   |
| ------------------------------ | --------- |
| `dry` with `FILL_DURING_CUT=1` | CONFIRMED |
| `short`, with a 2-minute cut   | CONFIRMED |

The `short` run used the build before the latest changes to orders and execution reports; the code
for bars is the same:

- **Minute bars after outage**: passed. Seven closes equal the download, with one bar corrected
  after the restore.
- **Not observed**: keep-up-to-date bars, cancel after 10182, API socket restart, and fill
  commission sequence.

The `all` run with `FILL_DURING_CUT=1` on 2026-12-30, with NautilusTrader `ce794ebdcf`, covered the
restart and the cuts of 2 and 6 minutes:

| Check                              | Restart      | 2-minute cut | 6-minute cut |
| ---------------------------------- | ------------ | ------------ | ------------ |
| Quotes after restore               | PASS         | PASS         | PASS         |
| 5-second bars after cut            | NOT OBSERVED | PASS         | PASS         |
| Minute bars after outage           | PASS         | PASS         | PASS         |
| Keep-up-to-date bars               | NOT OBSERVED | NOT OBSERVED | NOT OBSERVED |
| Cancel after 10182                 | NOT OBSERVED | NOT OBSERVED | NOT OBSERVED |
| API socket restart                 | PASS         | NOT OBSERVED | NOT OBSERVED |
| Orders across cut                  | NOT OBSERVED | INCONCLUSIVE | INCONCLUSIVE |
| Acceptance timing                  | PASS         | PASS         | PASS         |
| Shutdown cancels                   | PASS         | PASS         | PASS         |
| Historical ticks across cut        | NOT OBSERVED | PASS         | PASS         |
| Account summary across cut         | NOT OBSERVED | PASS         | PASS         |
| Fill commission sequence           | PASS         | PASS         | PASS         |
| Cash per currency                  | PASS         | PASS         | PASS         |
| Equity across restart              | PASS         |              |              |
| Fills across restart               | PASS         |              |              |
| Fill during cut                    |              | PASS         | PASS         |
| Order recovered after link restore |              | PASS         | PASS         |
| Cash and position after fills      | PASS         | PASS         | PASS         |

- **Orders across cut**: the observer looked for TWS's link notices under an older log module name.
  It therefore sent no order 30 seconds after the lost link and did not compare the orders with TWS
  after the restore. The observer now finds the notices.
- **Order recovered after link restore**: the run printed `INCONCLUSIVE` for the same reason. The
  table shows the verdict of the corrected observer on the recorded logs.
- **`long20`**: no cut took place. TWS sent no reply to the EUR/USD contract request within 30
  seconds, 5 minutes after the 6-minute cut ended, so the node stopped at startup. Half an hour later
  TWS answered the same request in 0.2 seconds.

A second `long20` run on 2026-12-30, with the corrected observer, has no result after the restore. TWS
made its daily restart 3 minutes into the cut, at the time set in TWS. When the network came back, TWS
logged in again and crashed 2 seconds later in macOS display code, so its API port stayed closed. Until
the end the adapter tried to reconnect, denied each new cancel because it was not connected, and kept
the two orders sent during the cut `SUBMITTED`. The `FAIL` rows of that run, for quotes and bars after
the restore, come from the closed port.

A `short` run with `FILL_DURING_CUT=1` followed on the same day, with the corrected observer and a cut
of 2 minutes:

- **Orders across cut**: `HELD`. The order canceled during the cut, the order sent before TWS reported
  the lost link, and the order that filled agree with TWS after the restore. The order sent 30 seconds
  after TWS lost its link stayed `ApiPending` in TWS, which never sent it to IB. The adapter kept it
  `SUBMITTED`, and TWS listed no open order at the end.
- **Fills, cash, positions, quotes, and bars**: passed. Seven minute bars equal the download.
- **Acceptance timing and shutdown cancels**: `INCONCLUSIVE`, because of the held order alone.
- **Historical ticks across cut**: `NOT OBSERVED`. The reply ended one second before the cut.

The `restart-short` run with `FILL_DURING_CUT=1` on 2026-12-31, with the adapter of
[#6087](https://github.com/nautechsystems/nautilus_trader/pull/6087) at that date:

| Check                              | Restart      | 2-minute cut |
| ---------------------------------- | ------------ | ------------ |
| Quotes after restore               | PASS         | PASS         |
| 5-second bars after cut            | NOT OBSERVED | PASS         |
| Minute bars after outage           | PASS         | FAIL         |
| Keep-up-to-date bars               | NOT OBSERVED | NOT OBSERVED |
| Cancel after 10182                 | NOT OBSERVED | NOT OBSERVED |
| API socket restart                 | PASS         | NOT OBSERVED |
| Orders across cut                  | NOT OBSERVED | PASS         |
| Acceptance timing                  | PASS         | PASS         |
| Shutdown cancels                   | PASS         | PASS         |
| Historical ticks across cut        | NOT OBSERVED | PASS         |
| Account summary across cut         | NOT OBSERVED | PASS         |
| Fill commission sequence           | PASS         | PASS         |
| Cash per currency                  | PASS         | PASS         |
| Equity across restart              | PASS         |              |
| Fills across restart               | PASS         |              |
| Fill during cut                    |              | PASS         |
| Order recovered after link restore |              | PASS         |
| Cash and position after fills      | PASS         | PASS         |

- **Minute bars after outage**: one of seven closes was published with a high of 1.05835, and the download
  gave 1.05840. The adapter requested the bars again 6 seconds into that minute, after the high. TWS leaves
  out what a bar did before such a request, as `market_data_open_bar_joined` shows in
  [the rust-ibapi probes](../ibapi/RESULTS.md). The check can fail this way after any cut.
- **Orders across cut**: the order sent 30 seconds after TWS lost its link was accepted after the restore.

- **Before a cut**: check that the daily restart time in TWS falls outside the run.

The `long20` and `listings` modes have no result for this adapter version.
