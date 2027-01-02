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

| Command                             | Does                                                                     |
| ----------------------------------- | ------------------------------------------------------------------------ |
| `cargo run -- list`                 | Lists the probes with their needs, duration, orders, and question        |
| `cargo run -- run <name> [options]` | Runs one probe                                                           |
| `cargo run -- orders`               | Lists the open orders of the probe client ids; exit 4 when there is one  |
| `cargo run -- cancel`               | Cancels them; `--ids <client>:<order>,...` adds held orders              |
| `cargo run -- place --client <id>`  | Places one EUR.USD or MES order and leaves it at TWS; see `place --help` |
| `cargo run -- tws [--wait-ok <s>]`  | Checks TWS and its data farms, and prints two API settings; exit 3 down  |

A run exits 0 when the probe ran to its end, whatever the verdict, 1 when it stopped on an error, 2
when a safety check refused it, and 4 when an order stayed open.

## Safety

- The port must be 7497 or 4002. The live ports 7496 and 4001, and any other port, are refused.
- Every connection checks that TWS manages exactly one account, the one in `TWS_ACCOUNT`, and stops
  before any order otherwise.
- Client ids are in `[898, 933]`.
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

| Probe                             | Needs       | Question                                                            |
| --------------------------------- | ----------- | ------------------------------------------------------------------- |
| `account_updates_second_request`  | TWS         | What does a second account-updates subscription get?                |
| `positions_cancel_and_outage`     | TWS         | Does cancelPositions stop the reply it cancels?                     |
| `orders_held`                     | TWS         | What does TWS do with a held order (`transmit` false)?              |
| `orders_held_linked`              | TWS         | How do held parents and children, and a refused bracket stop, act?  |
| `orders_cancel_refusals`          | TWS         | Which code answers a cancel of a working or finished order?         |
| `orders_listings`                 | TWS         | What do the order lists show after a cancel, and when they overlap? |
| `orders_modify_refused`           | TWS         | Is an order still working after a refused modify?                   |
| `orders_executions_clients`       | TWS         | Whose executions and commission reports does a request return?      |
| `orders_executions_days`          | TWS         | Does TWS end the executions reply for 0 to 7 days?                  |
| `orders_executions_time_filter`   | TWS         | What does the executions time filter cut off?                       |
| `orders_whatif`                   | TWS         | What does a what-if order return, and is it an order?               |
| `orders_cancel_fill_race`         | FX open     | What does a cancel that races a fill draw?                          |
| `orders_combo_fills`              | CME open    | How are the fills of a futures spread reported?                     |
| `positions_during_fill`           | CME open    | Does a position reply count exactly the listed executions?          |
| `contracts_price_units`           | LSE open    | Which unit are the price increments of a pence-quoted stock in?     |
| `market_data_historical_ticks`    | TWS         | What do historical tick requests return?                            |
| `market_data_one_second_bars`     | TWS         | Does a long range of one-second bars come back whole?               |
| `market_data_bar_ends_tick_limit` | FX open     | How do bar ends and a refused tick-by-tick request behave?          |
| `market_data_open_bar_joined`     | FX open     | Does a request sent while a bar is open miss its start?             |
| `market_data_fractional_trades`   | US open     | Do `Last` and `AllLast` trades carry fractional sizes?              |
| `farm_hmds_inactive`              | TWS, 40 min | Does an idle or restored HMDS farm report 2107?                     |
| `link_short_cut`                  | Network cut | Does a very short cut bring a 1102 with no 1100?                    |
| `link_long_outage`                | Network cut | Does a long outage end in 1102 or 1101, and do streams resume?      |
| `link_session_during_outage`      | Network cut | What does a client that connects during an outage receive?          |
| `orders_pending_1104`             | Network cut | What becomes of orders sent while TWS has lost its link?            |
| `orders_listing_held_reply`       | Network cut | When are order lists requested during an outage answered?           |
| `connect_restart_refusal`         | TWS restart | How does TWS refuse connections across a restart?                   |
| `orders_api_hold`                 | A person    | Does TWS hold an API order until someone answers a window?          |
| `orders_master_client`            | FX open     | Which clients receive another client's live execution?              |

Notes:

- "TWS" means that a signed-in paper TWS or IB Gateway is enough.
- `orders_held` also has `--restart` (a TWS restart) and `--outage` (a network cut),
  `positions_cancel_and_outage` has `--outage`, and `farm_hmds_inactive` has `--cut`.
- `orders_cancel_refusals --filled` and `orders_modify_refused --lse` add cases that need FX or LSE
  open. `orders_modify_refused` also reads Tokyo and London bars.
- `orders_cancel_refusals --timing` and `--timing-filled` run only a series of second cancels at
  longer and longer delays after the order ended, to find when 10148 turns into 10147.
- A probe that lacks a market data permission reports the claim as `NOT OBSERVED`.
- `market_data_bar_ends_tick_limit --day <yyyy-mm-dd>` asks about another finished Tuesday.
- `market_data_fractional_trades` needs a US stock market data subscription for the API. Without one,
  TWS refuses both streams with 10189.
- Non-US stocks are routed through SMART, since TWS can refuse a directly routed order with 10311.
- `orders_master_client` needs a Master API client ID, under Global Configuration > API > Settings.
  It listens with that ID and with client 930, and places its orders as client 928.

## Held API orders

`orders_api_hold` needs a person at TWS for about 10 minutes, a TWS restart included. It asks
whether TWS, with the order precautions on, holds an API order until someone answers a TWS window,
and what becomes of an order cancelled while it is held.

Rehearse first. This goes through every prompt, connects to nothing, and places no order:

```bash
cargo run -- run orders_api_hold --rehearse
```

Then run it, and do what each prompt says:

```bash
cargo run -- run orders_api_hold
```

With `--future` the probe places BUY 1 MES 2% below the market instead, and step 2 does not apply:

```bash
cargo run -- run orders_api_hold --future
```

1. Under Global Configuration > API > Precautions, clear "Bypass Order Precautions for API Orders",
   and click Apply, then OK. Leave the size limits as they normally are.
1. Restart TWS: File > Exit, start it again, and log in to the paper account. Click nothing in the
   windows TWS opens after the login.
1. Press Enter. The probe places BUY 20,000 EUR.USD 1% below the market.
1. Say whether a window is open, and type its title.
1. When asked, answer the window so that it goes ahead, and type the button you clicked.
1. Tick the setting again.

- The probe reads the setting through the API, and places no order while it stays ticked.
- When TWS sends the order instead of holding it, or opens no window, the probe records that,
  cancels the order, and ends.
- No prompt times out. The probe watches the order for 30 s after the cancel, and for 2 minutes
  after your answer.
- If you stop the probe early, run `cargo run -- cancel`, cancel any EUR.USD or MES order it left in TWS,
  and tick the setting again.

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
