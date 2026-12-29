# Outage Probes

These probes run a paper `LiveNode` on the NautilusTrader Interactive Brokers adapter, cut the
network or restart TWS, and compare what the adapter did with what TWS holds.

`../run.py run outage-MODE` runs `suite.sh MODE` and prints one verdict for its table of checks.
Run `suite.sh` directly when you do not need that verdict.

## Before you start

- Build the observer with `../build.sh` (see [Set up](../README.md#set-up)).
- Log in to paper TWS on port 7497, and close each dialog on its screen.
- Export the paper account as `TWS_ACCOUNT` in the terminal that runs the suite.
- Stop other API clients. Leave client IDs 930 to 937 free, and keep no EUR/USD order open.
- Start during the FX session, and keep it open for the run and its recovery. IDEALPRO closes
  daily from 17:00 to 17:15 New York time.
- Keep the run clear of the daily TWS restart time that your TWS is set to.
- For a network cut, use a Mac on Wi-Fi as its only internet connection. Connect it to power and
  disconnect Ethernet. The cut drops every remote session on that Mac.

> [!WARNING]
> The suite turns Wi-Fi off. It restores Wi-Fi on exit or Ctrl-C. If the network does not come
> back, turn Wi-Fi on in the menu bar and join your network again.

## Run a mode

```bash
cd nautilus
python3 run.py run outage-dry
```

The suite asks you to type `CUT` before it cuts Wi-Fi and `RESTART` before the manual TWS
restart. Any other answer, end of input, or a non-interactive terminal stops it before it connects.
After approval, choose **File > Restart** in TWS only when the suite asks, and answer each dialog
that TWS then shows at once.

| Mode            | What it does                                        | Time                              |
| --------------- | --------------------------------------------------- | --------------------------------- |
| `dry`           | Streams and paper orders, no cut                    | about 2 minutes, 5 with a fill    |
| `short`         | One 2-minute cut                                    | 7 to 9 minutes                    |
| `long`          | One 6-minute cut                                    | 11 to 13 minutes                  |
| `long20`        | One 20-minute cut                                   | 37 to 39 minutes                  |
| `cuts-long`     | `dry`, a control check, the 6 and 20-minute cuts    | about 52 minutes                  |
| `restart`       | One TWS restart                                     | about 12 minutes plus the restart |
| `restart-short` | A TWS restart, 60 s pause, then the 2-minute cut    | about 23 minutes plus the restart |
| `all`           | `dry`, the restart, a control check, all three cuts | about 86 minutes plus the restart |
| `listings`      | Open-order listings across one 300-second cut       | about 9 minutes                   |

Times for cut modes exclude the time Wi-Fi needs to reconnect.

To approve in advance, name exactly the confirmations the mode needs:

```bash
python3 run.py run outage-restart-short --confirm CUT,RESTART
```

The suite still requires an interactive terminal, and the **File > Restart** step stays manual.

## Options

Set these environment variables before the run:

| Variable              | Effect                                                                 |
| --------------------- | ---------------------------------------------------------------------- |
| `FILL_DURING_CUT=1`   | Adds filled EUR/USD orders; `dry`, `short`, `long`, `long20`, and more |
| `FILL_RACE=1`         | Three fill orders and a separate sampler; `short`, `long`, or `long20` |
| `SKIP_RESTART=1`      | Leaves the restart out of `all` and `restart-short`                    |
| `SKIP_LONG20=1`       | Leaves the 20-minute cut out of `all`                                  |
| `SUBMIT_AFTER_1100=0` | Skips the order submitted 30 s after TWS reports the lost link         |
| `WIFI=echo`           | Rehearsal: prints the Wi-Fi commands and leaves Wi-Fi on               |
| `NT_OUTAGE_RUNS_DIR`  | Writes run folders there instead of `nautilus/runs`                    |

`FILL_DURING_CUT=1` works with `dry`, `all`, `short`, `long`, `long20`, and `restart-short`.

To check the arguments and confirmations without a connection or a Wi-Fi change, run:

```bash
outage/suite.sh --validate short
```

To also check the account, TWS, the observer, and Wi-Fi, and then stop, use `--preflight` in place
of `--validate`.

To rehearse the countdown of a cut with Wi-Fi on, run:

```bash
WIFI=echo SHORT_CUT_SECS=10 outage/suite.sh short
```

## What a run does

The suite prints the UTC start and end of each phase. A preflight of about 90 seconds checks the
streams and places two paper orders, then cancels both at shutdown. It fails when no EUR/USD market
depth arrives. In `all` and `cuts-long`, a control check then requires AAPL contract details and
60 seconds of EUR/USD streams before the suite says that you can leave.

For a restart, the suite rings the bell and asks you to choose **File > Restart**:

- If the port stays open for 5 minutes, it skips the restart verdicts.
- If the port stays closed for 120 seconds, it rings again and repeats each minute. A TWS dialog or
  login screen keeps the port closed.
- It stops the run if the port stays closed for 10 minutes, or opens but no API session answers
  within 3 minutes.
- After the session answers, it records for 10 minutes.

For a cut, the suite records for 4 minutes after each shorter cut and 15 minutes after the
20-minute cut, with 60 seconds between cuts. It allows up to 1 more minute for order recovery. If
the internet does not return within 2 minutes, it stops the remaining cuts.

The suite stops with `TWS holds API orders in ApiPending` when the resting order never works and
the node logs `ApiPending`. It stops before any cut, restart prompt, or marketable order. Answer the
dialog or warning on the TWS screen, then run `dry` again.

A phase can record every check and then end with an error, for example with an order that the
adapter still shows as sent. The run then says `Stopped:`, and a `Why the run stopped` row in the
table names the check behind it and says whether all planned phases were recorded.

A `Left to do:` line under the final table names what the suite could not confirm:

- **Orders**: when TWS answers, cancel each working EUR/USD order in its Orders tab.
- **EUR cash**: compare the EUR cash and the EUR.USD position in TWS with the values before the run.

## Read the results

The run folder holds `summary.md`, and one folder per phase with `phase.log`, `observer.log`, and
`node.log`, all with UTC timestamps and the account code masked. The logs hold redacted order wire
metadata and depth clears. To compute the verdicts again from saved logs:

```bash
.build/bin/nt_outage_observer --replay-node-log PHASE_DIR
python3 outage/fill_race.py PHASE_DIR
```

The replay writes `fill-fees.log` into `PHASE_DIR`, so use a copy to keep the original.

Each check ends with one of these:

| Verdict        | Meaning                                                 |
| -------------- | ------------------------------------------------------- |
| `PASS`         | The behavior was seen and is as expected                |
| `FAIL`         | The behavior was seen and is wrong                      |
| `HELD`         | TWS still holds an order that the adapter shows as sent |
| `INCONCLUSIVE` | The logs do not decide                                  |
| `NOT OBSERVED` | The run did not produce the case                        |

`run.py` turns the table into one verdict: `REFUTED` if any check fails, `CONFIRMED` if a check
passes, none is open, and no order is left, and `NOT OBSERVED` otherwise. A cut or restart mode in
which no cut and no restart happened, such as a rehearsal, is never `CONFIRMED`.

## Checks

- **Minute bars after outage** (each cut and the restart): the node downloads the closed one-minute
  bars from five minutes before the outage and compares them with the bars it published. Each close
  appears once, or again only as a correction with the adapter's warning, and its last values equal
  the download. A different value, a missing close, or a repeat without a warning fails. Without a
  download the verdict is `NOT OBSERVED`. `dry` runs `Minute bar rehearsal`, which compares the
  closes it both published and downloaded.
- **Orders**: an order filled before its acknowledgement needs no `OrderAccepted`.
  `Orders across cut` and `Shutdown cancels` list the adapter's lines about unconfirmed cancels and
  held orders, and fail if a cancel failed. A comparison with incomplete recovery is
  `INCONCLUSIVE`. `HELD` means the only mismatch at the recovery deadline is a zero-fill order that
  the adapter shows as `Submitted` and TWS still reports as `ApiPending` or `PendingSubmit`.
- **API socket restart**: fails if an order recovery pass that started before TWS closed the port
  completes after it reopens.
- **Historical ticks across cut**: the node requests one fixed eight-minute EUR/USD quote window
  before, during, and after the cut. Before the cut, the runner tries up to three times, each after
  the historical data farm has been up for 15 seconds, and cuts while the next page is in flight.
  A pass needs the restored response to equal a later reference of the same window with at least
  2,000 rows, and no incomplete response labeled complete.
- **Account summary across cut**: a pass needs account updates to resume on the same node and a
  summary reply after restore. A second subscribe fails unless a reconnect or notice 1101 explains
  it.
- **Fill commission sequence**: each observed fill must have its execution and commission report
  and one fill event with the fee. A duplicate fill fails. Unmatched evidence is inconclusive.
- **Cash per currency** (`dry`, restart, and `short`): each account state must be a complete set of
  cash balances that matches IB's ledger, read by a separate client, within 0.01 per currency. IB
  sends ledger updates up to about three minutes apart, so a state may hold the cash TWS had in the
  180 seconds before it. When two fills come a second apart, IB can send one ledger update for
  both, so a state may also equal the ledger from before the fills plus the first of them. A state
  published while the API socket is down fails, and the first state after a restart must match
  within 10 seconds. The last state must equal the last ledger read.
- **Equity across restart**: equity less cash and accrued amounts must not change across the
  restart, and positions must be the same. A priced, non-FX holding may move up to 5% with its price.
- **Cash and position after fills** (`FILL_DURING_CUT=1`): each execution is booked once with the
  quantity, price, and fee TWS lists, EUR and USD cash move by the executions and fees, and
  positions end as before.

The tick and account checks are optional observations. They can add up to 4 minutes 45 seconds per
cut, and record `NOT OBSERVED` when their case does not happen.

## Fills around cuts and the restart

With `FILL_DURING_CUT=1`:

- **Restart**: the observer buys 20,000 EUR/USD with an immediate-or-cancel limit above the ask,
  waits for the fill and its fee, sells the filled quantity, and lists the executions from an
  independent client. After the restart, `Fills across restart` passes when each execution was
  published once with the listed quantity, price, and fee.
- **Cut**: the observer rests one 20,000 EUR/USD buy at the bid just before the cut. After restore
  it cancels the remainder and sells the filled quantity in up to three immediate-or-cancel orders.
  `Fill during cut` passes when an execution time inside the cut and the EUR cash check both hold.
  `Order recovered after link restore` passes when the adapter publishes one fill for each execution
  TWS lists, with the same quantity, price, and fee.
- **`dry`**: runs the restart fill without a restart, and checks that EUR cash returns to its start.

If the observer cannot confirm the cash, check the entry, the offsetting sales, and the EUR cash in
TWS before you place another order.

`FILL_RACE=1` places three 20,000 EUR/USD limits at least 3 seconds apart, then cuts Wi-Fi. A
sampler requests executions on client 935 and completed orders on client 936, about every 2 seconds,
and every 250 ms around the restore. Keep those two client IDs free. It adds these checks:

- **Terminal row before execution**: whether TWS shows an order as filled before it lists the
  execution. `OBSERVED` means a request sent after the first terminal row ended without the
  execution before any reply had it. `NOT OBSERVED` means a reply had it in time, and
  `INCONCLUSIVE` means the capture cannot decide.
- **Restore evidence before 1102**: when the first executions reply after restore arrived, relative
  to notice 1102. This row is informational.
- **Node inferred fill**: whether the node created a fill without an execution from IB.

## Open-order listings across a cut

`listings` sends only read requests and places nothing. Leave client IDs 941 to 947 free. It holds
Wi-Fi off for 300 seconds and records for 180 seconds after the internet returns. Each case uses
one socket for `reqOpenOrders` and one for `reqAllOpenOrders`:

- **a**: send once when Wi-Fi goes off. Is the request still pending at notice 1100, and how many
  `OpenOrderEnd` frames arrive before and after 1102?
- **b**: the same, with a second request as soon as each socket receives 1102. TWS puts no request
  ID on `OpenOrderEnd`, so a single end after the second send cannot name its request.
- **c**: open two new sockets after 1100 and list once. Does startup send 2110, and when does the
  listing end?

The run prints `listings/verdicts.tsv`, saves `listings/listing-wire.jsonl`, and reports a final
open-order count.
