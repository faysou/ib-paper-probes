"""Cash per currency and equity against the account values TWS reports."""

from decimal import Decimal

import orders
import tws
from runner import Phase, Scenario, Step

# IB sends the account values and the adapter publishes them within this time
UPDATE_SECONDS = 30
CASH_TOLERANCE = Decimal("0.01")
EQUITY_TOLERANCE = Decimal("0.001")


def account_values():
    with tws.Tws() as reader:
        values = reader.account_values()
    return {key: Decimal(value) for key, value in values.items()}


def balances(s):
    account = s.portfolio.account(account_id=s.account_id)
    return {str(ccy): money.as_decimal() for ccy, money in account.balances_total().items()}


def query(s):
    s.query_account(s.account_id, client_id=s.client)


def cash_matches(s):
    published = balances(s)
    expected = {
        ccy: value
        for (key, ccy), value in account_values().items()
        if key == "CashBalance" and ccy != "BASE" and value
    }
    wrong = sorted(
        ccy
        for ccy in expected.keys() | published.keys()
        if abs(published.get(ccy, Decimal(0)) - expected.get(ccy, Decimal(0))) > CASH_TOLERANCE
    )
    return (
        not wrong,
        f"currencies={sorted(expected)} different={wrong}" if expected else "no cash at TWS",
    )


def figures(s):
    equity = s.portfolio.equity(account_id=s.account_id)
    held = {str(ccy): money.as_decimal() for ccy, money in equity.items()}
    return held.get("EUR", Decimal(0)), balances(s).get("EUR", Decimal(0))


def buy(s):
    s.memo["before"] = figures(s)
    orders.limit(s, s.model.OrderSide.BUY, -orders.THROUGH)
    s.later(UPDATE_SECONDS - 5, lambda: query(s))


def counted_once(s):
    equity_before, cash_before = s.memo["before"]
    equity, cash = figures(s)
    bought = cash - cash_before
    beyond_cash = (equity - equity_before) - bought
    if abs(bought - orders.QUANTITY) > 1:
        return None, f"EUR cash moved {bought}, not {orders.QUANTITY}: the fill is not booked yet"
    return abs(
        beyond_cash
    ) <= 1, f"EUR cash moved {bought}, EUR equity moved {bought + beyond_cash}"


def sell_back(s):
    orders.flatten(s)
    s.later(UPDATE_SECONDS - 5, lambda: query(s))


def equity_is_net_liquidation(s):
    values = account_values()
    base = next(ccy for key, ccy in values if key == "NetLiquidation")
    expected = values[("NetLiquidation", base)]
    equity = s.portfolio.equity(account_id=s.account_id)
    held = {str(ccy): money.as_decimal() for ccy, money in equity.items()}
    if set(held) != {base}:
        return False, f"equity is in {sorted(held)}, not in the base currency {base} only"
    difference = abs(held[base] - expected) / expected
    return (
        difference <= EQUITY_TOLERANCE,
        f"equity differs from NetLiquidation by {difference:.4%} in {base}",
    )


SCENARIO = Scenario(
    question="Do the cash balances and the equity of the node match TWS?",
    expected="cash per currency equals IB's, an FX fill counts once, and equity equals "
    "NetLiquidation when the client has the base currency",
    places="one filled EUR/USD buy of 20,000, sold back",
    duration="about 3 minutes",
    needs="FX market open, and an adapter that reports IB cash balances per currency",
    phases=(
        Phase(
            (
                Step(
                    "compare the cash balances with TWS",
                    "each currency equals IB's cash within 0.01",
                    cash_matches,
                    query,
                ),
                Step(
                    "buy 20,000 EUR/USD without a base currency",
                    "EUR equity moves by the EUR cash only, so the position is not added again",
                    counted_once,
                    buy,
                    seconds=UPDATE_SECONDS,
                ),
                Step(
                    "sell it back and compare the cash again",
                    "each currency equals IB's cash within 0.01",
                    cash_matches,
                    sell_back,
                    seconds=UPDATE_SECONDS,
                ),
            )
        ),
        Phase(
            (
                Step(
                    "restart the node with the base currency of the account",
                    "equity equals IB's NetLiquidation within 0.1%",
                    equity_is_net_liquidation,
                    query,
                    seconds=15,
                ),
            ),
            base_currency=True,
        ),
    ),
)
