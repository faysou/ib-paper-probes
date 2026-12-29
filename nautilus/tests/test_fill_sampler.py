import asyncio
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

import fill_sampler
import frames
from saved_logs import stamp
from test_fill_race import ACCOUNT

HERE = Path(__file__).resolve().parent


class MemoryWriter:
    def __init__(self):
        self.packets = []
        self.closed = False
        self.transport = self

    def write(self, packet):
        self.packets.append(packet)

    def is_closing(self):
        return self.closed

    def close(self):
        self.closed = True

    def abort(self):
        self.closed = True

    def get_write_buffer_size(self):
        return 0


class WireSampling(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        self.records = []
        self.sampler = fill_sampler.FillRaceSampler(
            HERE, ACCOUNT, lambda kind, **fields: self.records.append((kind, fields))
        )
        self.executions = self.sampler.executions
        self.completed = self.sampler.completed
        self.executions.writer = MemoryWriter()
        self.completed.writer = MemoryWriter()

    def receive(self, lane, code, payload=b""):
        self.sampler.receive(
            (stamp(len(self.records)), (code + 200).to_bytes(4, "big") + payload),
            lane,
        )

    async def test_restore_cadence_continues_while_completed_orders_are_pending(self):
        clock = 0
        self.sampler.restoring_at = 0
        self.sampler.link_at = 0

        async def advance(interval):
            nonlocal clock
            clock = round(clock + interval, 3)
            for req in tuple(self.executions.pending):
                self.receive(self.executions, 55, frames.integer_field(1, req))
            if clock == 0.75:
                self.receive(self.completed, 102)

        loop = asyncio.get_running_loop()
        with (
            patch.object(loop, "time", lambda: clock),
            patch.object(asyncio, "sleep", advance),
            patch.object(fill_sampler, "POST_NOTICE_SECONDS", 0.7),
        ):
            reason = await self.sampler.sample()

        self.assertEqual(reason, "complete")
        self.assertEqual(clock, 0.75)
        self.assertEqual(
            [
                (kind, fields["name"], fields["req"])
                for kind, fields in self.records
                if kind in ("send", "request_skipped")
            ],
            [
                ("send", "executions", 1),
                ("send", "completed-orders", 1),
                ("send", "executions", 2),
                ("request_skipped", "completed-orders", 2),
                ("send", "executions", 3),
                ("request_skipped", "completed-orders", 3),
            ],
        )

    async def test_sampler_requests_completed_orders_without_open_orders(self):
        samples = list(range(16, 75))
        now = asyncio.get_running_loop().time()
        for sample in samples:
            self.sampler.send_sample(sample, now)
            self.receive(self.completed, 102)
            self.receive(self.executions, 55, frames.integer_field(1, sample))

        self.assertEqual(samples, list(range(16, 75)))
        self.assertEqual(
            [int.from_bytes(packet[4:8], "big") - 200 for packet in self.completed.writer.packets],
            [99] * 59,
        )
        self.assertEqual(
            [int.from_bytes(packet[4:8], "big") - 200 for packet in self.executions.writer.packets],
            [7] * 59,
        )
        first = self.executions.writer.packets[0]
        self.assertEqual(int.from_bytes(first[:4], "big"), len(first) - 4)
        fields = frames.protobuf_fields(first[8:])
        self.assertEqual(fields[(1, 0)], 16)
        self.assertEqual(frames.protobuf_fields(fields[(2, 2)]), {(1, 0): 931, (2, 2): ACCOUNT})
        self.assertEqual(
            [(fields["name"], fields["req"]) for kind, fields in self.records if kind == "reply"],
            [(name, req) for req in samples for name in ("CompletedOrdersEnd", "ExecutionDataEnd")],
        )
        self.assertEqual(self.records.count(("baseline_ready", {})), 1)
        self.assertNotIn(ACCOUNT.decode(), repr(self.records))

    async def test_completed_request_timeout_does_not_stop_execution_samples(self):
        now = asyncio.get_running_loop().time()
        self.sampler.send_sample(1, now - fill_sampler.REQUEST_TIMEOUT)
        self.receive(self.executions, 55, frames.integer_field(1, 1))
        self.sampler.expire(self.completed, now)
        self.sampler.send_sample(2, now)
        self.receive(self.executions, 55, frames.integer_field(1, 2))
        late_stamp = stamp(len(self.records))
        self.receive(self.completed, 102)
        self.sampler.send_sample(3, now)
        self.receive(self.completed, 102)

        self.assertEqual(
            [
                (kind, fields["name"], fields["req"])
                for kind, fields in self.records
                if "req" in fields
            ],
            [
                ("send", "executions", 1),
                ("send", "completed-orders", 1),
                ("request_timeout", "executions", 1),
                ("reply", "ExecutionDataEnd", 1),
                ("request_timeout", "completed-orders", 1),
                ("send", "executions", 2),
                ("request_skipped", "completed-orders", 2),
                ("reply", "ExecutionDataEnd", 2),
                ("reply", "CompletedOrdersEnd", 1),
                ("send", "executions", 3),
                ("send", "completed-orders", 3),
                ("reply", "CompletedOrdersEnd", 3),
            ],
        )
        late = next(
            fields
            for kind, fields in self.records
            if kind == "reply" and fields["time"] == late_stamp
        )
        self.assertEqual(
            late,
            {
                "name": "CompletedOrdersEnd",
                "source": "completed-orders",
                "sample": 1,
                "req": 1,
                "late": True,
                "time": late_stamp,
            },
        )

    async def test_execution_requests_are_bounded_and_late_end_keeps_its_id(self):
        now = asyncio.get_running_loop().time()
        for req in range(1, fill_sampler.MAX_EXECUTION_REQUESTS + 2):
            self.sampler.send_sample(req, now - fill_sampler.REQUEST_TIMEOUT)
            self.receive(self.completed, 102)
        self.sampler.expire(self.executions, now)
        end_stamp = stamp(len(self.records))
        self.receive(self.executions, 55, frames.integer_field(1, 2))
        self.sampler.expire(self.executions, now + fill_sampler.LATE_REPLY_SECONDS)

        self.assertEqual(len(self.executions.writer.packets), fill_sampler.MAX_EXECUTION_REQUESTS)
        self.assertEqual(
            len(self.completed.writer.packets), fill_sampler.MAX_EXECUTION_REQUESTS + 1
        )
        self.assertEqual(
            [
                fields["req"]
                for kind, fields in self.records
                if kind == "request_timeout" and fields["name"] == "executions"
            ],
            list(range(1, fill_sampler.MAX_EXECUTION_REQUESTS + 1)),
        )
        self.assertEqual(
            self.records[-1],
            (
                "reply",
                {
                    "name": "ExecutionDataEnd",
                    "source": "executions",
                    "sample": 2,
                    "req": 2,
                    "late": True,
                    "time": end_stamp,
                },
            ),
        )
        self.assertTrue(self.executions.writer.closed)
        self.assertFalse(self.completed.writer.closed)

    async def test_known_link_loss_pauses_reconnects_until_restore_start(self):
        records = []
        with TemporaryDirectory() as temp:
            directory = Path(temp)
            phases = directory / "phase.log"
            original = f"{stamp(0)} FILL_RACE_ARM\n{stamp(0)} CUT\n"
            phases.write_text(original)

            class Sampler(fill_sampler.FillRaceSampler):
                async def session(self, lane):
                    if not self.restoring():
                        body = (4 + 200).to_bytes(4, "big") + frames.integer_field(3, 1100)
                        self.receive((stamp(0), body), lane)
                        raise TimeoutError
                    self.link_at = (
                        asyncio.get_running_loop().time() - fill_sampler.POST_NOTICE_SECONDS
                    )
                    records.append(("connected", {}))

            sampler = Sampler(
                directory,
                ACCOUNT,
                lambda kind, **fields: records.append((kind, fields)),
            )
            waits = []

            async def wait(interval):
                waits.append(interval)
                if len(waits) == 2:
                    phases.write_text(original + f"{stamp(500)} RESTORE_START\n")
                elif len(waits) > 2:
                    self.fail("Sampler did not resume at RESTORE_START")

            with patch.object(asyncio, "sleep", wait):
                await sampler.run_lane(sampler.executions)
        self.assertEqual(waits, [0.25, 0.25])
        self.assertEqual(
            records[1:],
            [
                ("session_error", {"name": "executions", "reason": "TimeoutError"}),
                ("sampling_paused", {"name": "executions", "reason": "1100"}),
                ("sampling_resumed", {"name": "executions", "reason": "restore_start"}),
                ("connected", {}),
            ],
        )
