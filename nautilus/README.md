# NautilusTrader Probes

Scenarios and outage probes for the NautilusTrader Interactive Brokers adapter on a paper account.

> [!WARNING]
> These programs place real orders on your paper account. They stop before any order unless TWS
> listens on a paper port (7497 or 4002) and manages exactly the account in `TWS_ACCOUNT`, which
> starts with `DU`.

Some scenarios and most outage checks need Interactive Brokers adapter changes that are not yet in
a NautilusTrader release.

## Set up

1. Get a NautilusTrader checkout with those changes and build its Python extension in it with
   `make build-debug`.
1. Start paper TWS with the API enabled on port 7497, and log in.
1. Export the two variables:

   ```bash
   export NAUTILUS_CHECKOUT=/path/to/nautilus_trader
   read -rs TWS_ACCOUNT && export TWS_ACCOUNT
   ```

   The second line reads your paper account code without showing it.

For the outage probes, also build the observer:

```bash
./build.sh
```

`build.sh` builds the observer from the checkout's `HEAD`, or from `NAUTILUS_REVISION`, and puts it
in `.build`. `./build.sh --test` runs its unit tests first. The Python scenarios use the extension
you built in the checkout, whatever `NAUTILUS_REVISION` says.

## Run a probe

```bash
python3 run.py list
python3 run.py run order_life
```

Each scenario prints its question, steps, expected answer, what it places, how long it takes, and
what it needs. It then prints `STEP` lines, each with its expected result and verdict, and ends with
one `VERDICT:` line. The exit status is 0 whatever the verdict.

## Scenarios

| Scenario                      | Question                                                            | Needs unreleased changes |
| ----------------------------- | ------------------------------------------------------------------- | ------------------------ |
| `order_life`                  | Accept, modify, cancel, and fill reach node and TWS                 | no                       |
| `bracket_accepted`            | A good bracket stays linked, with and without an entry fill         | no                       |
| `bracket_refused`             | A refused stop or take profit ends the whole bracket                | yes                      |
| `bracket_entry_filled`        | A refused stop when the entry fills before the cancel               | yes                      |
| `bracket_strategy_cancel`     | A strategy cancel that races its own submit                         | yes                      |
| `account_equity`              | Cash per currency and equity match TWS                              | yes                      |
| `bars_history`                | Live one-minute bars equal the history download                     | no                       |
| `restart_recovery`            | A restarted node takes back its working order                       | no                       |
| `finished_while_disconnected` | An order that ends while the node is disconnected, then cancelled   | yes                      |
| `shared_reference`            | A node start meets two orders of another client with one `orderRef` | yes                      |
| `shared_reference_live_fill`  | Another client's fill carries a node order's ID as `orderRef`       | yes                      |
| `fill_during_start`           | A fill that arrives between two of the node's startup reads         | yes                      |
| `combo_fill_while_down`       | A calendar spread that fills while the node is down                 | yes                      |
| `new_instrument_fill`         | Fills of a contract the node never loaded arrive exactly once       | yes                      |
| `history_at_start`            | A start and a restart book each past execution exactly once         | yes                      |
| `held_order`                  | An order that TWS holds behind an order precaution (TWS setting)    | yes                      |
| `startup_chains`              | A node loads the chain of a contract configured by its ID           | yes                      |
| `leftovers`                   | No order is left open                                               | no                       |

The scenarios above `fill_during_start` in the table need the FX market open, and trade EUR/USD,
20,000, on `IDEALPRO`. `fill_during_start`, `combo_fill_while_down`, `new_instrument_fill`, and
`held_order` trade one or two MES contracts and need CME open; `fill_during_start` also needs FX.
`history_at_start` places nothing and needs no open market. The scenarios use client IDs 948 to 950.

The two `shared_reference` scenarios, `fill_during_start`, `combo_fill_while_down`, and
`new_instrument_fill` also place orders as client 926, through
[`ibprobe place`](../ibapi/README.md#commands), so they need Rust. They trade back what the run
bought or sold. `finished_while_disconnected` connects the execution client through a relay on the local machine, which it mutes and cuts; the network stays up.

Each scenario ends by canceling its orders and selling back its position, then checks the open
orders with a connection that shares no code with the adapter. If the node leaves an order behind,
that check cancels it and the scenario is `REFUTED`. `restart_recovery` leaves one order open
between its two nodes; if the second node does not start, the same check cancels it.

## Cases

A scenario with cases runs each one on its own. Name cases to run only those:

```bash
python3 run.py run fill_during_start node_after_positions other_after_positions
```

`fill_during_start`, `combo_fill_while_down`, `new_instrument_fill`, and `history_at_start` keep
the node's cache across its restarts in a Redis container that they start and remove, so they need
Docker.

### Fills during a start

The node of `fill_during_start` connects through a relay on the local machine. From the node's PnL
subscription, which ends the connection of its execution client, the relay keeps back the node's
next requests of one kind until TWS has the fill. It changes when a request reaches TWS, not what
either side sends. Each step prints the reads it saw, with their times.

| Case                     | Who trades, and when the fill arrives                                         |
| ------------------------ | ----------------------------------------------------------------------------- |
| `node_before_positions`  | The node's order, before the node reads positions                             |
| `node_after_positions`   | The node's order, between the position read and the execution and order reads |
| `node_before_completed`  | The node's order, after the executions read and before completed orders       |
| `node_after_reads`       | The node's order, after the last startup read                                 |
| `other_before_positions` | Another client's order, before the node reads positions                       |
| `other_after_positions`  | Another client's order, between the position read and the later reads         |
| `combo_before_positions` | The node's cached calendar spread, before the node reads positions            |
| `eurusd_lookback`        | The node's EUR/USD order, met by a start with a lookback of one day           |

The node's orders wait at TWS under a time condition that an earlier node run gave them. A case
reads `NOT OBSERVED` when TWS had the fill before the aim.

### Past executions

`history_at_start` reads TWS once for the executions of all clients, their commission reports, the
positions, and the orders it lists. It then starts a node on an empty cache that configures EUR/USD
only, with a reconciliation lookback that covers those executions. It compares fills and positions,
stops the node, starts it again on the same cache, and compares again. On a day with trades, run it
after the other scenarios to check all their executions.

It asks for the 6 days before today, and `HISTORY_DAYS` sets fewer, down to 0 for the current UTC
day alone. TWS can leave a request for earlier days without an end: the scenario then checks the
current day, and starts the node without a lookback. It reads `NOT OBSERVED`, and starts no node,
when TWS lists no execution, and when TWS makes an execution during the run.

The verdict is `REFUTED` for each execution that the node lacks, holds twice, or holds with another
quantity, price, or commission, for each fill TWS does not list, for each position that differs, and
for each fill, position, or realized PnL that the restart changes. A difference that the adapter's
[Interactive Brokers guide](https://github.com/nautechsystems/nautilus_trader/blob/develop/docs/integrations/interactive_brokers.md)
documents is listed with its sentence and does not refute. So are the fills that the engine makes
up from a position or an order report.

### Startup chains

`startup_chains` places nothing. Each case configures one contract by its IB contract ID, which it
reads from TWS, and compares the contracts per expiry in the node's cache with those TWS lists.

| Case             | Configured contract                          | Chain                            |
| ---------------- | -------------------------------------------- | -------------------------------- |
| `futures`        | The front MES contract, by ID alone          | MES futures                      |
| `stock_options`  | SPY, by ID and security type, no exchange    | SPY options of the next two days |
| `future_options` | Continuous MES, by ID and type, no exchange  | MES options of the next two days |

### Held order

`held_order` needs one TWS setting changed by hand:

1. In Global Configuration > API > Precautions, untick "Bypass Order Precautions for API Orders".
   The scenario reads the setting through the API, and places no order while it is ticked.
1. Run `python3 run.py run held_order`. It places BUY 1 MES, 2% below the last price.
1. Tick the setting again.

The account needs no MES market data, which is what makes TWS hold the order with error 354.

## Outage probes

`run.py run outage-MODE` runs the network cut and TWS restart probes. They need macOS for the
network cut. See [outage/README.md](outage/README.md).

## Results

See [RESULTS.md](RESULTS.md).

## Code

- `scenarios/`: `runner.py` runs a scenario, `node.py` builds the node, `orders.py` places and
  checks orders, `tws.py` reads TWS itself, `relay.py` cuts the node's connection or holds its
  requests, and `other_client.py` places another client's orders. `futures.py` has the MES months
  and the way back to the starting position, `fills.py` compares a node's fills with TWS's, and
  `cache_store.py` runs the cache database. Each other file is one scenario.
- `observer/`: the Rust observer of the outage probes. `checks/` computes its verdicts from the logs.
- `outage/`: the suite that drives the observer, and the Python wire recorders.
- `tests/`: offline tests. Run them with `PYTHONPATH=outage python3 -m unittest discover -s tests`.
  Tests that replay logs through the observer skip until `build.sh` has built it.
