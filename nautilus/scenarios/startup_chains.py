"""Chains that a node loads at its start from a contract given by its IB contract ID.

The IDs come from TWS at the start of a case, since those of futures change every quarter.
"""

from collections import Counter
from datetime import UTC, datetime

import tws
from runner import Case, Phase, Scenario, Step

# Days ahead that the option chains reach
OPTION_DAYS = 2
# Both clients of the node load the chain, and TWS sends thousands of option contracts for it
CONNECT_SECONDS = 400


def contract_id(security_type, symbol, exchange):
    with tws.Tws() as reader:
        return reader.contracts(security_type, symbol, exchange)[0]["contract_id"]


def futures_chain():
    """A continuous future lists the ID of its front contract."""
    return [{"conId": contract_id("CONTFUT", "MES", "CME"), "build_futures_chain": True}]


def options(security_type, symbol, exchange):
    return [
        {
            "secType": security_type,
            "conId": contract_id(security_type, symbol, exchange),
            "build_options_chain": True,
            "min_expiry_days": 0,
            "max_expiry_days": OPTION_DAYS,
        }
    ]


def loaded(s, kind):
    """Number of unexpired instruments of one kind in the node's cache, by expiry date."""
    today = f"{datetime.now(UTC):%Y%m%d}"
    dates = Counter(
        f"{datetime.fromtimestamp(i.expiration_ns / 1e9, UTC):%Y%m%d}"
        for i in s.cache.instruments()
        if type(i).__name__ == kind
    )
    return {day: count for day, count in sorted(dates.items()) if day >= today}


def futures_match(s):
    node = loaded(s, "FuturesContract")
    with tws.Tws() as reader:
        listed = Counter(row["expiry"] for row in reader.contracts("FUT", "MES", "CME"))
    return bool(node) and node == dict(sorted(listed.items())), f"node={node} TWS={dict(listed)}"


def options_match(security_type, symbol, exchange):
    def check(s):
        node = loaded(s, "OptionContract")
        if not node:
            return False, "the node loaded no option"
        with tws.Tws() as reader:
            listed = {
                day: len(reader.contracts(security_type, symbol, exchange, day)) for day in node
            }
        return node == listed, f"node={node} TWS={listed}"

    return check


def case(name, contracts, expected, check):
    step = Step("compare the loaded chain with TWS", expected, check)
    phase = Phase((step,), contracts=contracts, connect_seconds=CONNECT_SECONDS, quotes=False)
    return Case(name, (phase,))


SCENARIO = Scenario(
    question="Does a node load the chain of a contract that its configuration names by ID?",
    expected="as many contracts per expiry as TWS lists",
    places="nothing",
    duration="about 7 minutes",
    needs="an adapter that completes such a contract from TWS",
    cases=(
        case(
            "futures",
            futures_chain,
            "every unexpired MES month, from the contract ID alone",
            futures_match,
        ),
        case(
            "stock_options",
            lambda: options("STK", "SPY", "SMART"),
            "the SPY options of each loaded expiry, with no exchange configured",
            options_match("OPT", "SPY", "SMART"),
        ),
        case(
            "future_options",
            lambda: options("CONTFUT", "MES", "CME"),
            "the MES options of each loaded expiry, with no exchange configured",
            options_match("FOP", "MES", "CME"),
        ),
    ),
)
