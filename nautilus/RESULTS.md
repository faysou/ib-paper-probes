# NautilusTrader Results

All results: TWS 10.54 (server version 228) on a paper account, NautilusTrader 0.72.0 with
unreleased Interactive Brokers adapter changes, and rust-ibapi 6.3.0.

## Scenarios

| Scenario                  | Question                                                    | Verdict   | Date       |
| ------------------------- | ----------------------------------------------------------- | --------- | ---------- |
| `order_life`              | Accept, modify, cancel, and fill reach node and TWS         | CONFIRMED | 2026-12-29 |
| `bracket_accepted`        | A good bracket stays linked, with and without an entry fill | CONFIRMED | 2026-12-29 |
| `bracket_refused`         | A refused stop or take profit ends the whole bracket        | CONFIRMED | 2026-12-29 |
| `bracket_entry_filled`    | A refused stop when the entry fills before the cancel       | CONFIRMED | 2026-12-29 |
| `bracket_strategy_cancel` | A strategy cancel that races its own submit                 | CONFIRMED | 2026-12-29 |
| `account_equity`          | Cash per currency and equity match TWS                      | CONFIRMED | 2026-12-29 |
| `bars_history`            | Live one-minute bars equal the history download             | CONFIRMED | 2026-12-29 |
| `restart_recovery`        | A restarted node takes back its working order               | CONFIRMED | 2026-12-29 |
| `leftovers`               | No order is left open                                       | CONFIRMED | 2026-12-29 |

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

| Run                                  | Verdict      |
| ------------------------------------ | ------------ |
| `dry` with `FILL_DURING_CUT=1`       | CONFIRMED    |
| `short` rehearsal with Wi-Fi left on | NOT OBSERVED |

The `long`, `long20`, and `listings` modes have no result for this adapter version.
