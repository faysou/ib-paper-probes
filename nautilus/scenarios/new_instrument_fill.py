"""Fills of a contract that the node never loaded, over a lost connection and over a restart.

The node configures EUR/USD only, and another client trades MES. The node has to load the contract
for its first fill, so the fill and its instrument reach the node's engines at the same time.
"""

import futures
import other_client
from fills import compare, node_fills, node_position
from runner import Case, Scenario, Step

CASE = {}
INSTRUMENTS = ("EUR/USD.IDEALPRO",)
# How long the node's connection stays cut after the other client's order filled
AWAY = 5


def instrument(s):
    return s.model.InstrumentId.from_str(futures.INSTRUMENT_IDS[CASE["symbol"]])


def unloaded(s):
    loaded = s.cache.instrument(instrument(s)) is not None
    CASE["loaded_early"] = loaded
    return (None if loaded else True), f"{CASE['symbol']} in the node's cache: {loaded}"


def trade():
    """Buys one contract as the other client, and notes the execution."""
    known = futures.executions(CASE["symbol"]).keys()
    other_client.place_mes("buy", CASE["month"])
    CASE["required"] |= futures.wait_for_executions(CASE["symbol"], known).keys()


def trade_while_cut(s):
    s.relay.cut()
    trade()
    s.later(AWAY, s.relay.restore)


def held_once(s):
    """Whether the node holds each required execution once, and the position of TWS."""
    executions = futures.executions(CASE["symbol"])
    comparison = compare(node_fills(s.cache, instrument(s)), executions, CASE["required"])
    held, expected = node_position(s.cache, instrument(s)), futures.position(CASE["symbol"])
    evidence = (
        f"executions of the case={len(CASE['required'])}; {comparison.describe()}; "
        f"node position={held:g} TWS position={expected:g}"
    )
    if CASE["loaded_early"]:
        return None, f"not aimed: the node had the instrument before the fill; {evidence}"
    return comparison.clean() and held == expected, evidence


def begin(month, symbol):
    def before():
        CASE.clear()
        CASE.update(month=month, symbol=symbol, required=set())

    return before


def first_step():
    return Step("start a node that configures EUR/USD only", "MES is not loaded", unloaded)


def restart(number, text, before=None):
    return futures.node_phase(
        number,
        (Step(text, "each execution once, and TWS's position", held_once, seconds=8),),
        INSTRUMENTS,
        before=before,
    )


SCENARIO = Scenario(
    question="Does each fill of a contract the node never loaded reach it exactly once, over a reconnect and a restart?",
    expected="the node holds each TWS execution once, with price and commission, and TWS's position",
    places="market buys of one MES contract from client 926, at most one at a time, traded back",
    duration="about 6 minutes",
    needs="CME open, client ID 949 as TWS's Master API client ID, no MES trade earlier on the day, Docker for the cache database, and Rust to trade",
    before=futures.start_up,
    after=futures.shut_down,
    cases=(
        Case(
            "reconnect",
            (
                futures.node_phase(
                    21,
                    (
                        first_step(),
                        Step(
                            "cut the node's connection, buy 1 MES as another client, and restore",
                            "the execution once, and TWS's position",
                            held_once,
                            trade_while_cut,
                            seconds=60,
                        ),
                    ),
                    INSTRUMENTS,
                    relay=True,
                ),
                restart(21, "start the node again on its cache"),
            ),
            before=begin("near", futures.NEAR),
            after=futures.clean_up,
        ),
        Case(
            "restart",
            (
                futures.node_phase(22, (first_step(),), INSTRUMENTS),
                restart(22, "buy 1 MES while the node is down, and start it", before=trade),
                restart(22, "start it a second time"),
            ),
            before=begin("far", futures.FAR),
            after=futures.clean_up,
        ),
    ),
)
