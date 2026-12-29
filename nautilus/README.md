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
| `leftovers`                   | No order is left open                                               | no                       |

All except `leftovers` need the FX market open. The orders are EUR/USD, 20,000, on `IDEALPRO`.
The scenarios use client IDs 948 to 950.

The two `shared_reference` scenarios also place orders as client 926, through
[`ibprobe place`](../ibapi/README.md#commands), so they need Rust. They trade back what the run
bought or sold. `finished_while_disconnected` connects the execution client through a relay on the
local machine, which it mutes and cuts; the network stays up.

Each scenario ends by canceling its orders and selling back its position, then checks the open
orders with a connection that shares no code with the adapter. If the node leaves an order behind,
that check cancels it and the scenario is `REFUTED`. `restart_recovery` leaves one order open
between its two nodes; if the second node does not start, the same check cancels it.

## Outage probes

`run.py run outage-MODE` runs the network cut and TWS restart probes. They need macOS for the
network cut. See [outage/README.md](outage/README.md).

## Results

See [RESULTS.md](RESULTS.md).

## Code

- `scenarios/`: `runner.py` runs a scenario, `node.py` builds the node, `orders.py` places and
  checks orders, `tws.py` reads TWS itself, `relay.py` cuts the node's connection,
  `other_client.py` places another client's orders, and each other file is one scenario.
- `observer/`: the Rust observer of the outage probes. `checks/` computes its verdicts from the logs.
- `outage/`: the suite that drives the observer, and the Python wire recorders.
- `tests/`: offline tests. Run them with `PYTHONPATH=outage python3 -m unittest discover -s tests`.
  Tests that replay logs through the observer skip until `build.sh` has built it.
