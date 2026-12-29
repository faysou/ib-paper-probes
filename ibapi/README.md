# TWS and rust-ibapi Probes

`ibprobe` runs one probe at a time against paper TWS or IB Gateway. Each probe asks one question
about TWS behavior, states the answer it expects, does the steps, and prints a verdict. It is built
on the released `ibapi` 6.3.0 crate. Results of past runs are in [RESULTS.md](RESULTS.md).

## Run one probe in five minutes

You need:

- [Rust](https://rustup.rs)
- Paper TWS or IB Gateway, signed in, with the API enabled and "Read-Only API" off
- The paper account code, which starts with `DU`

From this folder:

```bash
read -rs TWS_ACCOUNT && export TWS_ACCOUNT
cargo run -- run orders_held
```

The `read` line takes the account code without showing it. Set `TWS_PORT=4002` for IB Gateway; the
default is 7497.

The probe prints its question, steps, expected answer, and what it places. It then logs every reply
with a UTC time, prints each claim with its evidence, checks that none of its orders stays open, and
ends with a `VERDICT:` line. The same text goes to `runs/<UTC time>-<probe>.log`.

## Commands

| Command                             | Does                                                                    |
| ----------------------------------- | ----------------------------------------------------------------------- |
| `cargo run -- list`                 | Lists the probes with their needs, duration, orders, and question       |
| `cargo run -- run <name> [options]` | Runs one probe                                                          |
| `cargo run -- orders`               | Lists the open orders of the probe client ids; exit 4 when there is one |
| `cargo run -- cancel`               | Cancels them; `--ids <client>:<order>,...` adds held orders             |
| `cargo run -- place --client <id>`  | Places one EUR.USD order and leaves it at TWS; see `place --help`       |
| `cargo run -- tws [--wait-ok <s>]`  | Checks that TWS answers and its data farms are OK; exit 3 when not      |

A run exits 0 when the probe ran to its end, whatever the verdict, 1 when it stopped on an error, 2
when a safety check refused it, and 4 when an order stayed open.

## Safety

- The port must be 7497 or 4002. The live ports 7496 and 4001, and any other port, are refused.
- Every connection checks that TWS manages exactly one account, the one in `TWS_ACCOUNT`, and stops
  before any order otherwise.
- Client ids are in `[900, 929]`.
- The account code is masked as `DU***` in all output, as are the `submitter` user name and the
  frames that library warnings quote.
- The program refuses to run when `IBAPI_RECORDING_DIR` or `IBAPI_RAW_CAPTURE_DIR` is set, because
  raw captures hold the account code.
- Quantities are small. Resting orders are priced far from the market, and every order ends
  cancelled or flat. Market orders fill and are traded back.

Run the probes on a paper account that nothing else is trading: `cancel` and the check at the end
of a run act on every open order of the probe client ids.

## Read a verdict

Each claim is `CONFIRMED` (seen), `REFUTED` (the opposite was seen), or `NOT OBSERVED` (the run did
not reach the case, such as no fill or no cut). The `VERDICT:` line of a run is:

- `REFUTED` if any claim is refuted
- Otherwise `CONFIRMED` if every claim is confirmed
- Otherwise `NOT OBSERVED`, which is not a pass

A verdict describes one run on one TWS version, one library version, and one market state. The
printed evidence shows what TWS sent.

## Probes

| Probe                            | Needs       | Question                                                            |
| -------------------------------- | ----------- | ------------------------------------------------------------------- |
| `account_updates_second_request` | TWS         | What does a second account-updates subscription get?                |
| `positions_cancel_and_outage`    | TWS         | Does cancelPositions stop the reply it cancels?                     |
| `orders_held`                    | TWS         | What does TWS do with a held order (`transmit` false)?              |
| `orders_held_linked`             | TWS         | How do held parents and children, and a refused bracket stop, act?  |
| `orders_cancel_refusals`         | TWS         | Which code answers a cancel of a working or finished order?         |
| `orders_listings`                | TWS         | What do the order lists show after a cancel, and when they overlap? |
| `orders_modify_refused`          | TWS         | Is an order still working after a refused modify?                   |
| `orders_executions_time_filter`  | TWS         | What does the executions time filter cut off?                       |
| `orders_whatif`                  | TWS         | What does a what-if order return, and is it an order?               |
| `orders_cancel_fill_race`        | FX open     | What does a cancel that races a fill draw?                          |
| `orders_combo_fills`             | CME open    | How are the fills of a futures spread reported?                     |
| `contracts_price_units`          | LSE open    | Which unit are the price increments of a pence-quoted stock in?     |
| `market_data_historical_ticks`   | TWS         | What do historical tick requests return?                            |
| `market_data_one_second_bars`    | TWS         | Does a long range of one-second bars come back whole?               |
| `farm_hmds_inactive`             | TWS, 40 min | Does an idle or restored HMDS farm report 2107?                     |
| `link_short_cut`                 | Network cut | Does a very short cut bring a 1102 with no 1100?                    |
| `link_long_outage`               | Network cut | Does a long outage end in 1102 or 1101, and do streams resume?      |
| `link_session_during_outage`     | Network cut | What does a client that connects during an outage receive?          |
| `orders_pending_1104`            | Network cut | What becomes of orders sent while TWS has lost its link?            |
| `orders_listing_held_reply`      | Network cut | When are order lists requested during an outage answered?           |
| `connect_restart_refusal`        | TWS restart | How does TWS refuse connections across a restart?                   |
| `orders_api_hold`                | A person    | Does TWS still send a held order after `ApiCancelled`?              |

Notes:

- "TWS" means that a signed-in paper TWS or IB Gateway is enough.
- `orders_held` also has `--restart` (a TWS restart) and `--outage` (a network cut),
  `positions_cancel_and_outage` has `--outage`, and `farm_hmds_inactive` has `--cut`.
- `orders_cancel_refusals --filled` and `orders_modify_refused --lse` add cases that need FX or LSE
  open. `orders_modify_refused` also reads Tokyo and London bars.
- `orders_cancel_refusals --timing` and `--timing-filled` run only a series of second cancels at
  longer and longer delays after the order ended, to find when 10148 turns into 10147.
- A probe that lacks a market data permission reports the claim as `NOT OBSERVED`.
- Non-US stocks are routed through SMART, since TWS can refuse a directly routed order with 10311.

## Held API orders

`orders_api_hold` needs a person at TWS. TWS holds an order until someone transmits it, and the
probe asks you to act on three held orders, one at a time, in about 10 minutes.

Rehearse first. This goes through every prompt, connects to nothing, and places no order:

```bash
cargo run -- run orders_api_hold --rehearse
```

Set these in paper TWS before the run, and put them back after it:

1. Under Global Configuration > API > Precautions, clear "Bypass Order Precautions for API Orders".
1. Under Global Configuration > Presets > Stocks > Precautionary Settings, set Size Limit to 1.

The probe places BUY 2 AAPL at 1.00, which breaks that limit and cannot fill. The settings follow
IBKR's description of the precautions and have not been tried on a TWS, so the first order checks
them. If TWS does not hold it, the probe cancels it, says what to change, and stops before you act.

Each prompt says what to click and what should happen. Answer with what you did:

| Answer | You                    |
| ------ | ---------------------- |
| `t`    | transmitted the order  |
| `c`    | cancelled it           |
| `n`    | clicked nothing        |
| `g`    | found nothing to click |

- No prompt times out, and the 2-minute watch starts at your answer.
- An answer that differs from what the round asks reads `NOT OBSERVED` for that round. In the
  round that leaves the order alone, `g` counts as `n`.
- If you stop the probe early, cancel any AAPL row at 1.00 in TWS, run `cargo run -- cancel`, and
  put the settings back.

On a Mac, [one command](../README.md#runs-that-need-a-person) runs this probe and then a network
cut.

## Network cuts and TWS restarts

Run a probe that needs a cut or a restart by itself and follow its prompts, or use a session script,
which runs them unattended.

| Script                            | Does                                                         |
| --------------------------------- | ------------------------------------------------------------ |
| `sessions/run_outage_session.sh`  | macOS only: turns the Wi-Fi off four times, about 45 minutes |
| `sessions/run_restart_session.sh` | Runs the restart probes around a TWS auto-restart            |

The outage script takes the whole machine offline. Before it does, it asks you to type `CUT`, or
takes `--confirm CUT`. It starts a watchdog that turns the Wi-Fi on again even if the script dies.
The restart script changes nothing on the machine and takes `RESTART` or `--confirm RESTART`:

```bash
sessions/run_outage_session.sh --plan
sessions/run_restart_session.sh --restart-at 23:45
```

Times are UTC. Rehearse either script with `--dry-run`: it cuts and restarts nothing, so the probes
that need it end `NOT OBSERVED`. Each session writes its logs and a summary under `runs/`.

## Privacy

Run logs hold order ids, position quantities, and account activity. `runs/` is ignored by Git; read
a log before you share it.
