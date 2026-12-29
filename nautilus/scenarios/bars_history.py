"""Live one-minute bars against the history download of the same minutes."""

from datetime import UTC, datetime, timedelta

from runner import Phase, Scenario, Step

BAR_TYPE = "EUR/USD.IDEALPRO-1-MINUTE-MID-EXTERNAL"
LIVE_SECONDS = 200


def bar_type(s):
    return s.model.BarType.from_str(BAR_TYPE)


def subscribe(s):
    s.subscribe_bars(bar_type(s), client_id=s.client)


def published(s):
    return len(s.bars) >= 2, f"{len(s.bars)} bars published"


def download(s):
    if not s.bars:
        return
    first = datetime.fromtimestamp(min(s.bars) / 1e9, UTC)
    s.request_bars(bar_type(s), start=first - timedelta(minutes=2), client_id=s.client)


def values(bar):
    return tuple(str(v) for v in (bar.open, bar.high, bar.low, bar.close))


def equal(s):
    downloaded = {bar.ts_event: values(bar) for bar in s.history}
    shared = sorted(s.bars.keys() & downloaded.keys())
    different = [ts for ts in shared if values(s.bars[ts]) != downloaded[ts]]
    if not shared:
        return None, f"no minute both published and downloaded ({len(downloaded)} downloaded)"
    evidence = f"{len(shared)} minutes compared, {len(different)} different"
    for ts in different[:3]:
        evidence += f"; {ts}: published {values(s.bars[ts])} downloaded {downloaded[ts]}"
    return not different, evidence


SCENARIO = Scenario(
    question="Do the live bars equal the history download?",
    expected="the same open, high, low, and close for every minute in both",
    places="nothing",
    duration="about 4 minutes",
    needs="FX market open",
    phases=(
        Phase(
            (
                Step(
                    "subscribe to one-minute EUR/USD mid bars",
                    "at least two closed bars",
                    published,
                    subscribe,
                    seconds=LIVE_SECONDS,
                ),
                Step(
                    "download the same minutes",
                    "every shared minute has the same values",
                    equal,
                    download,
                    seconds=20,
                ),
            )
        ),
    ),
)
