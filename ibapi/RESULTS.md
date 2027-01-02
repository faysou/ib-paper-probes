# Results

Verdicts of runs against paper TWS. The TWS column gives the build and, in brackets, the server
version from the handshake. A verdict describes one run; see [how to read one](README.md#read-a-verdict).

| Probe                             | Question                                               | Verdict        | Date       | TWS         | Library     |
| --------------------------------- | ------------------------------------------------------ | -------------- | ---------- | ----------- | ----------- |
| `account_updates_second_request`  | What does a second account-updates subscription get?   | `CONFIRMED`    | 2026-12-29 | 10.54 (228) | ibapi 6.3.0 |
| `positions_cancel_and_outage`     | Does cancelPositions stop the reply it cancels?        | `CONFIRMED`    | 2026-12-29 | 10.54 (228) | ibapi 6.3.0 |
| `orders_held`                     | What does TWS do with a held order?                    | `CONFIRMED`    | 2026-12-29 | 10.54 (228) | ibapi 6.3.0 |
| `orders_held_linked`              | How do held parents and a refused bracket stop act?    | `CONFIRMED`    | 2026-12-29 | 10.54 (228) | ibapi 6.3.0 |
| `orders_cancel_refusals`          | Which code answers a cancel of a finished order?       | `CONFIRMED`    | 2026-12-29 | 10.54 (228) | ibapi 6.3.0 |
| `orders_cancel_refusals --filled` | The same for a filled order                            | `CONFIRMED`    | 2026-12-29 | 10.54 (228) | ibapi 6.3.0 |
| `orders_cancel_refusals --timing` | Until when does a cancelled order draw 10148?          | `CONFIRMED`    | 2026-12-29 | 10.54 (228) | ibapi 6.3.0 |
| `... --timing-filled`             | The same for a filled order                            | `CONFIRMED`    | 2026-12-29 | 10.54 (228) | ibapi 6.3.0 |
| `orders_listings`                 | What do the order lists show after a cancel?           | `CONFIRMED`    | 2026-12-29 | 10.54 (228) | ibapi 6.3.0 |
| `orders_modify_refused --lse`     | Is an order still working after a refused modify?      | `CONFIRMED`    | 2026-12-29 | 10.54 (228) | ibapi 6.3.0 |
| `orders_executions_clients`       | Whose executions does an executions request return?    | `CONFIRMED`    | 2027-01-02 | 10.54 (228) | ibapi 6.3.0 |
| `orders_executions_days`          | Does TWS end the executions reply for 0 to 7 days?     | `REFUTED`      | 2027-01-02 | 10.54 (228) | ibapi 6.3.0 |
| `orders_executions_time_filter`   | What does the executions time filter cut off?          | `CONFIRMED`    | 2026-12-29 | 10.54 (228) | ibapi 6.3.0 |
| `orders_whatif`                   | What does a what-if order return, and is it an order?  | `CONFIRMED`    | 2026-12-29 | 10.54 (228) | ibapi 6.3.0 |
| `orders_cancel_fill_race`         | What does a cancel that races a fill draw?             | `CONFIRMED`    | 2026-12-29 | 10.54 (228) | ibapi 6.3.0 |
| `orders_combo_fills`              | How are the fills of a futures spread reported?        | `CONFIRMED`    | 2026-12-29 | 10.54 (228) | ibapi 6.3.0 |
| `positions_during_fill`           | Do positions count exactly the listed executions?      | `CONFIRMED`    | 2026-12-29 | 10.54 (228) | ibapi 6.3.0 |
| `contracts_price_units`           | Are the price increments of a pence stock in pounds?   | `CONFIRMED`    | 2026-12-29 | 10.54 (228) | ibapi 6.3.0 |
| `market_data_historical_ticks`    | What do historical tick requests return?               | `CONFIRMED`    | 2026-12-29 | 10.54 (228) | ibapi 6.3.0 |
| `market_data_one_second_bars`     | Does a long range of one-second bars come back whole?  | `CONFIRMED`    | 2026-12-29 | 10.54 (228) | ibapi 6.3.0 |
| `market_data_bar_ends_tick_limit` | How do bar ends and a refused tick request behave?     | `CONFIRMED`    | 2026-12-29 | 10.54 (228) | ibapi 6.3.0 |
| `market_data_open_bar_joined`     | Does a bar joined while open miss its start?           | `CONFIRMED`    | 2026-12-31 | 10.54 (228) | ibapi 6.3.0 |
| `market_data_fractional_trades`   | Do `Last` and `AllLast` carry fractional sizes?        | `NOT OBSERVED` | 2026-12-30 | 10.54 (228) | ibapi 6.3.0 |
| `farm_hmds_inactive`              | Does an idle HMDS farm report 2107?                    | `CONFIRMED`    | 2026-12-29 | 10.54 (228) | ibapi 6.3.0 |
| `orders_api_hold`                 | Does TWS hold an API order until a window is answered? | `REFUTED`      | 2026-12-29 | 10.54 (228) | ibapi 6.3.0 |
| `orders_master_client`            | Which clients receive another client's live execution? | `CONFIRMED`    | 2026-12-29 | 10.54 (228) | ibapi 6.3.0 |
| `link_short_cut`                  | Does a very short cut bring a 1102 with no 1100?       | Not run        | -          | -           | -           |
| `link_long_outage`                | Does a long outage end in 1102 or 1101?                | Not run        | -          | -           | -           |
| `link_session_during_outage`      | What does a client that connects in an outage receive? | Not run        | -          | -           | -           |
| `orders_pending_1104`             | What becomes of orders sent while the link is lost?    | Not run        | -          | -           | -           |
| `orders_listing_held_reply`       | When are lists requested in an outage answered?        | Not run        | -          | -           | -           |
| `connect_restart_refusal`         | How does TWS refuse connections across a restart?      | Not run        | -          | -           | -           |

The code of a cancel of a finished order:

- TWS answers by the time since the order ended, not by the connection. It answers 10148 with the
  state at first, and 10147 (not found) later.
- A cancelled order drew 10148 up to 8 s after its `Cancelled` status, either code at 10 s, and
  10147 from 15 s. A filled order drew 10148 up to 20 s after `Filled`, and 10147 from 48 s.
- A server time request, an open orders request, and another order's cancel or placement in between
  changed neither answer.
- A held order that its cancel discarded drew 10148 on a new connection 19 s later.
- Not settled: where the limits lie between those times, and whether they depend on the TWS version
  or the order. Server 223 answered 10148 after a reconnect, at a delay that was not recorded.

An API order held by an order precaution (`orders_api_hold`), with "Bypass Order Precautions for API
Orders" off:

- **EUR.USD, 1% below the market, first order after a TWS restart**: TWS sent it 0.4 s after
  `ApiPending`, and no window opened. A restart alone does not make TWS hold orders.
- **MES, 2% below the market, no market data subscription for it** (`--future`): `ApiPending`, then
  error 354, "You are trying to submit an order without having market data for this instrument". No
  window opened, and the open orders request listed the order as `ApiPending`. The cancel drew
  `Cancelled` with a permanent ID, 202 "Order was discarded", and 161, and TWS did not send the order in
  the next 3 minutes.
- **2026-12-28, the same MES order placed by another program**: TWS opened a window within 0.1 s and
  sent no error. It held that order and every later API order until someone answered the window
  2 h 27 min later. The window's text was not recorded, and why TWS opened one that day is not settled.

An earlier form of `orders_api_hold` saw the size precaution on 2026-12-29. With a stock Size Limit
of 1, TWS held an AAPL order (`ApiPending`, notice 383). The cancel drew `Cancelled`, 202 "Order was
discarded", and 161, with a permanent ID: TWS drops such an order for good.

Executions of other clients (`orders_executions_clients`), one run on 2027-01-02, for the last 7 days:

- A client that was not the Master API client and had placed no order got all 644 executions, of 17
  client IDs. The master client got the same.
- All 615 executions of single instruments came with their commission report. The 29 of combos themselves had none.
- TWS ended both replies, for 7 days, in about a second. A run 26 s later drew 208 executions and no end, for
  7 and for 4 days, as described below for `orders_executions_days`.

Executions of earlier days (`orders_executions_days`), two runs on the evening of 2026-12-29, with 316
executions that day:

- `last_n_days` 0 returned all 316 and its end in about 10 ms.
- Each of `last_n_days` 1 to 7 returned the same 316, none of an earlier day, and no end within 30 s. A
  request without days right after was answered as usual.
- `last_n_days` 2 with a start time drew error 322, "Error processing request."
- That morning, in an earlier TWS session, a 7-day request ended and held executions of 2026-12-28. The
  cause is not settled.

Two runs on 2026-12-30, at 00:05 and 00:06 UTC, in the same TWS session as the evening before:

| `last_n_days` | First run                     | One minute later              |
| ------------- | ----------------------------- | ----------------------------- |
| 0 and 1       | 0 executions, end             | 0 executions, end             |
| 2             | 405 executions, end in 0.8 s  | 405 executions, no end        |
| 3 to 5        | 436 executions, end in 0.2 s  | 405 executions, no end        |
| 6 and 7       | 405 executions, no end        | 405 executions, no end        |

- **Day**: a day starts at midnight UTC. At 23:06 UTC, 0 days returned all executions of the UTC day.
- **Cause**: not known. A long request is not needed for it: after the restart, the first request was
  for 2 days.
- **Same session, 08:40 UTC**: with 102 executions that day, 0 days ended in 25 ms, and none of 1 to 7
  days ended. TWS had reconnected to IB at 05:17 UTC, so a new connection to IB does not help.
- **After a restart of TWS**: at 09:02 UTC, 45 s after TWS started, the first request, 2 days with a
  start time, got no end. After it, 0 days ended and none of 1 to 7 days did, so a restart does not
  help either.
- **Start time**: every request with a start time drew error 322, also as the first request of a
  connection. The one exception is the first request after the restart, which got no reply.

Two runs on 2027-01-02, a day without trades, at 07:24 and 07:27 UTC:

- 3 days returned the 66 executions of 2026-12-31 and their end, with and without a start time. 0 to 2 days ended
  with no execution.
- 4 to 7 days returned 208 executions and no end. A NautilusTrader node that asked for 4 days with a start time got error 322.
- So a start time alone does not cause error 322: TWS sent it for a number of days that gets no end without one.

Fractional trade sizes (`market_data_fractional_trades`), AAPL and SPY on 2026-12-30: TWS refused both
streams with 10189, because the account has no US stock market data subscription for the API. The question
is open.

Bars at a request's end, and the tick-by-tick limit (`market_data_bar_ends_tick_limit`), AAPL trades
and EUR.USD midpoints on Tuesday 2026-12-15, two runs on 2026-12-29:

- The 17:00 hourly bar of a request ending 17:30 UTC is the 17:00 30-minute bar. Requests ending 20:30
  and 22:00 UTC returned the same full hour, which differs: AAPL volume 1929153 against 848766.
- A weekly bar whose request ends on that Tuesday, at 17:30 or 22:00 UTC, is dated 2026-12-15 and
  holds the whole day. Ending Friday, it is dated 2026-12-18.
- A sixth tick-by-tick instrument drew 10190. A cancel of that request drew 300 "Can't find EId".

Bars joined while open (`market_data_open_bar_joined`), EUR.USD one-minute midpoints, two runs of 14 minutes
in all on 2026-12-31:

- **8 s after the start**: the first batch left the open bar out each time. TWS then built it without the
  seconds before the request: the open, high, or low differed from the download in 11 of 14 bars.
- **23 and 38 s after the start**: the batch held the open bar, and the updates kept its high and low.
  4 of 28 bars still missed a high or low.
- **Every joined bar** had the close of the download, and all 14 bars of a request opened before them equal
  the download.

Positions during fills (`positions_during_fill`): two runs of 20 MES market orders, with executions,
positions, and executions again requested about every 0.1 s. In 1,309 passes the two execution lists were
equal, and each position counted exactly those executions. In 4 more passes an execution arrived in
between. A third run stopped early, after 3 fills, with 123 passes that agreed.

Another client's live execution:

- TWS sends it to the Master API client ID, and to no client that is not the master.
- rust-ibapi 6.3.0 delivers it to no subscription, the order update stream included. It hands a
  client another client's execution only in the reply to an executions request.

Limits of a verdict:

- `orders_held`: an open orders request within 100 ms of a held placement drew a status-only
  `ApiPending` with permanent ID 0 in 3 of 5 requests.
- `farm_hmds_inactive`: other programs used the same TWS during the run, so the farms may not have
  been idle for the whole 40 minutes.

Not run:

- The probes that need a network cut or a TWS restart, including `orders_held --restart`,
  `orders_held --outage`, `positions_cancel_and_outage --outage`, and `farm_hmds_inactive --cut`.
  Their session scripts were only rehearsed with `--dry-run`.
