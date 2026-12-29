"""A paper LiveNode on the adapter, with a strategy that runs the steps of a phase."""

import time
import traceback
from datetime import timedelta
from pathlib import Path

import orders
import tws
from nautilus_trader import model
from nautilus_trader.adapters import interactive_brokers as ib
from nautilus_trader.common import Environment, FileWriterConfig, LoggerConfig, LogLevel
from nautilus_trader.live import LiveNode
from nautilus_trader.trading import Strategy, StrategyConfig
from relay import Relay
from runner import DATA_CLIENT_ID, EXEC_CLIENT_ID, VERDICTS

WARMUP_SECONDS = 8


class Probe(Strategy):
    def __init__(self, phase):
        config = {"strategy_id": model.StrategyId.from_str("PROBE-001")}
        if phase.claim_orders:
            config["external_order_instrument_ids"] = [orders.instrument_id(model)]
        super().__init__(StrategyConfig(**config))
        self.model = model
        self.steps = list(phase.steps)
        self.keep_orders = phase.keep_orders
        self.account_id = model.AccountId.from_str("IB-" + tws.account())
        self.client = model.ClientId.from_str("IB")
        self.results = []
        # Order events by client order ID, and whatever a step keeps for a later one
        self.events = {}
        self.bars = {}
        self.history = []
        self.memo = {}
        self.alerts = 0
        self.relay = Relay(tws.HOST, tws.port()) if phase.relay else None

    def later(self, seconds, action):
        self.alerts += 1
        self.clock.set_time_alert(
            f"probe-{self.alerts}",
            self.clock.utc_now() + timedelta(seconds=seconds),
            lambda _: self.guarded(action),
        )

    def guarded(self, action):
        try:
            action()
        except Exception:
            print(f"STEP failed to run:\n{traceback.format_exc()}", flush=True)
            self.results.append(None)
            self.finish()

    def on_start(self):
        self.subscribe_quotes(orders.instrument_id(model), client_id=self.client)
        self.later(WARMUP_SECONDS, self.next_step)

    def next_step(self):
        if not self.steps:
            self.finish()
            return
        step = self.steps.pop(0)
        print(f"STEP {step.text}", flush=True)
        if step.act:
            step.act(self)
        self.later(step.seconds, lambda: self.judge(step))

    def judge(self, step):
        result, evidence = step.check(self)
        print(f"  expected: {step.expected}", flush=True)
        print(f"  {VERDICTS[result]}: {evidence}", flush=True)
        self.results.append(result)
        self.next_step()

    def finish(self):
        if not self.keep_orders:
            orders.cancel_all(self)
            self.later(5, lambda: orders.flatten(self))
        self.later(12, lambda: self.shutdown_system("Scenario done"))

    def on_order_event(self, event):
        key = str(event.client_order_id)
        self.events.setdefault(key, []).append(type(event).__name__)
        reason = getattr(event, "reason", None)
        print(f"  event {type(event).__name__} {key}" + (f" reason={reason}" if reason else ""))

    def on_bar(self, bar):
        self.bars[bar.ts_event] = bar

    def on_historical_bars(self, bars):
        self.history.extend(bars)


def build(phase, port, logs):
    base_currency = None
    if phase.base_currency:
        with tws.Tws() as reader:
            currencies = [c for key, c in reader.account_values() if key == "NetLiquidation"]
        base_currency = model.Currency.from_str(currencies[0])
    provider = ib.InteractiveBrokersInstrumentProviderConfig(
        load_ids={orders.instrument_id(model)},
        convert_exchange_to_mic_venue=False,
    )
    data = ib.InteractiveBrokersDataClientConfig(
        host=tws.HOST,
        port=tws.port(),
        client_id=DATA_CLIENT_ID,
        connection_timeout=20,
        request_timeout=60,
        instrument_provider=provider,
        use_regular_trading_hours=False,
    )
    execution = ib.InteractiveBrokersExecutionClientConfig(
        host=tws.HOST,
        port=port,
        client_id=EXEC_CLIENT_ID,
        account_id=tws.account(),
        connection_timeout=20,
        request_timeout=30,
        fetch_all_open_orders=phase.all_orders,
        instrument_provider=provider,
        base_currency=base_currency,
    )
    logging = {"stdout_level": LogLevel.ERROR, "is_colored": False}
    if logs:
        logging["fileout_level"] = LogLevel.ERROR
        logging["file_config"] = FileWriterConfig(directory=logs, file_name="node")
    return (
        LiveNode.builder("IB-PROBE", model.TraderId.from_str("PROBE-001"), Environment.LIVE)
        .with_logging(LoggerConfig(**logging))
        .with_reconciliation(True)
        .with_timeout_connection_secs(90)
        .with_delay_post_stop_secs(5)
        .add_data_client(None, ib.InteractiveBrokersDataClientFactory(), data)
        .add_exec_client(None, ib.InteractiveBrokersExecutionClientFactory(), execution)
        .build()
    )


def run_phase(phase, logs):
    """Runs one node to the end and returns a result per step."""
    strategy = Probe(phase)
    node = build(phase, strategy.relay.port if strategy.relay else tws.port(), logs)
    node.add_strategy(strategy)
    try:
        node.run()
    finally:
        node.dispose()
    missing = len(phase.steps) - len(strategy.results)
    return strategy.results + [None] * max(missing, 0)


def log_check(logs):
    """Confirms that the node logged no ERROR line."""
    errors = [
        line
        for path in Path(logs).iterdir()
        for line in path.read_text(errors="replace").splitlines()
        if "[ERROR]" in line
    ]
    print("STEP check of the node log")
    print("  expected: no ERROR line")
    print(f"  {VERDICTS[not errors]}: ERROR lines={len(errors)}")
    for line in errors:
        print(f"    {line}")
    return not errors


def final_check(client_id):
    """Confirms that no order of the scenario is open, and cancels one that the node left behind."""
    time.sleep(2)
    with tws.Tws() as reader:
        left = [order for order in reader.open_orders() if order["client_id"] == str(client_id)]
    if left:
        with tws.Tws(client_id) as owner:
            for order in left:
                owner.cancel_order(order["order_id"])
            time.sleep(3)
    with tws.Tws() as reader:
        still = reader.open_orders()
    mine = [order for order in still if order["client_id"] == str(client_id)]
    result = not left and not mine
    print("STEP final check of open orders")
    print("  expected: the node leaves no order of the scenario open")
    print(
        f"  {VERDICTS[result]}: left by the node={len(left)} still open={len(mine)} "
        f"open orders of all clients={len(still)}"
    )
    return result
