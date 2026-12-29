import asyncio
import unittest
from io import StringIO
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

import frames
import listing

ACCOUNT = b"DU" + b"0" * 7


def body(message_id, payload=b""):
    return message_id.to_bytes(4, "big") + payload


def notice(code, request_id=77):
    return body(204, frames.integer_field(1, request_id) + frames.integer_field(3, code))


def rows(client, *events):
    return [
        {
            "time": f"2026-12-08T12:00:00.{index:03d}Z",
            "client_id": client,
            "kind": kind,
            **fields,
        }
        for index, (kind, fields) in enumerate(events, 1)
    ]


class ListingVerdicts(unittest.TestCase):
    def test_decodes_safe_wire_metadata(self):
        cases = (
            (notice(2110), ("notice", {"wire_id": 204, "req": 77, "code": 2110})),
            (body(205, ACCOUNT), ("order", {"wire_id": 205})),
            (body(253), ("end", {"wire_id": 253})),
            (body(53, b"1\0"), ("end", {"wire_id": 53})),
            (body(302), None),
        )
        for packet, expected in cases:
            with self.subTest(packet=packet[:4]):
                self.assertEqual(listing.decode_listing_frame(packet), expected)
        with self.assertRaisesRegex(ValueError, "missing error code"):
            listing.decode_listing_frame(body(204))

    def test_single_listing_reports_before_after_and_absent_ends(self):
        initial = ("send", {"stage": "initial"})
        lost = ("notice", {"code": 1100})
        restored = ("notice", {"code": 1102})
        end = ("end", {})
        for notices, expected in (
            (
                (lost, end, restored),
                "1 OpenOrderEnd in capture (1 before 1102, 0 after)",
            ),
            (
                (lost, restored, end),
                "1 OpenOrderEnd in capture (0 before 1102, 1 after)",
            ),
            ((lost, restored), "0 OpenOrderEnd in capture (0 before 1102, 0 after)"),
        ):
            with self.subTest(notices=notices):
                status, evidence = listing.listing_answer("a", True, rows(941, initial, *notices))
                self.assertEqual(status, "ANSWERED")
                self.assertEqual(evidence.split(". ")[0], expected)

    def test_repeat_orders_anonymous_ends_around_second_send(self):
        captured = rows(
            943,
            ("send", {"stage": "initial"}),
            ("notice", {"code": 1100}),
            ("end", {}),
            ("notice", {"code": 1102}),
            ("send", {"stage": "restore"}),
            ("end", {}),
        )
        self.assertEqual(
            listing.listing_answer("b", True, captured),
            (
                "ANSWERED",
                "2 OpenOrderEnd in capture (1 before 1102, 1 after). "
                "initial send 2026-12-08T12:00:00.001Z, 1100 2026-12-08T12:00:00.002Z, "
                "OpenOrderEnd 2026-12-08T12:00:00.003Z, 1102 2026-12-08T12:00:00.004Z, "
                "restore send 2026-12-08T12:00:00.005Z, OpenOrderEnd 2026-12-08T12:00:00.006Z",
            ),
        )

    def test_verdicts_keep_question_and_request_sockets_distinct(self):
        captured = (
            rows(
                941,
                ("send", {"stage": "initial"}),
                ("end", {}),
                ("notice", {"code": 1100}),
            )
            + rows(
                943,
                ("send", {"stage": "initial"}),
                ("end", {}),
                ("notice", {"code": 1100}),
                ("notice", {"code": 1102}),
                ("send", {"stage": "restore"}),
                ("end", {}),
            )
            + rows(
                945,
                ("notice", {"code": 2110}),
                ("send", {"stage": "initial"}),
                ("notice", {"code": 1102}),
            )
            + rows(
                946,
                ("send", {"stage": "initial"}),
                ("notice", {"code": 1102}),
                ("failure", {"reason": "EOF"}),
            )
            + [{"kind": "window_complete"}]
        )
        verdicts = listing.listing_verdicts(captured)
        self.assertEqual(
            [(q, status) for q, status, _ in verdicts],
            [("a", "NOT RUN"), ("b", "NOT RUN"), ("c", "PARTIAL")],
        )
        self.assertIn("initial listing completed before 1100", verdicts[0][2])
        self.assertIn("initial listing completed before 1100", verdicts[1][2])
        self.assertIn(
            "reqOpenOrders (client 945) 0 OpenOrderEnd in capture (0 before 1102, 0 after)",
            verdicts[2][2],
        )
        self.assertIn("reqAllOpenOrders (client 946)", verdicts[2][2])
        self.assertTrue(
            verdicts[2][2].endswith("2110 unconfirmed during this outage, capture incomplete")
        )


class Writer:
    def __init__(self):
        self.packets = []
        self.listed = asyncio.Event()
        self.closed = False

    def write(self, data):
        self.packets.append(data)
        if data in (frames.protobuf_request(5), frames.protobuf_request(16)):
            self.listed.set()

    async def drain(self):
        pass

    def is_closing(self):
        return self.closed

    def close(self):
        self.closed = True


class ListingSessions(unittest.IsolatedAsyncioTestCase):
    async def test_new_session_reads_2110_and_sends_after_account_verified(self):
        reader = asyncio.StreamReader()
        for packet in (
            b"223\0",
            notice(2110),
            body(209),
            body(215, frames.bytes_field(1, ACCOUNT)),
        ):
            reader.feed_data(frames.length_frame(packet))
        writer = Writer()
        with TemporaryDirectory() as directory:
            probe = listing.ListingProbe(Path(directory), ACCOUNT, StringIO())
            lane = probe.lanes["c"][1]
            with patch.object(asyncio, "open_connection", return_value=(reader, writer)) as connect:
                task = asyncio.create_task(probe.session(lane))
                try:
                    await asyncio.wait_for(writer.listed.wait(), 1)
                finally:
                    task.cancel()
                    await asyncio.gather(task, return_exceptions=True)
            connect.assert_awaited_once_with("127.0.0.1", 7497)
        self.assertEqual(
            writer.packets,
            [
                b"API\0" + frames.length_frame(b"v213..228"),
                frames.length_frame(body(271, b"\x08\xb2\x07")),
                b"\x00\x00\x00\x04\x00\x00\x00\xd8",
            ],
        )
        self.assertEqual(
            [row["kind"] for row in probe.rows],
            ["connected", "notice", "ready", "send"],
        )
        self.assertTrue(writer.closed)
        self.assertNotIn(ACCOUNT.decode(), probe.output.getvalue())

    async def test_repeat_sends_once_at_1102(self):
        with TemporaryDirectory() as directory:
            probe = listing.ListingProbe(Path(directory), ACCOUNT, StringIO())
            lane = probe.lanes["b"][0]
            writer = lane.writer = Writer()
            probe.send(lane, "initial")
            probe.receive(lane, notice(1100))
            (Path(directory) / "RESTORE_START").touch()
            probe.receive(lane, notice(1102))
            probe.receive(lane, notice(1102))
            probe.receive(lane, body(253))
        self.assertEqual(writer.packets, [b"\0\0\0\x04\0\0\0\xcd"] * 2)
        self.assertEqual(
            [(row["kind"], row.get("stage"), row.get("code")) for row in probe.rows],
            [
                ("send", "initial", None),
                ("notice", None, 1100),
                ("notice", None, 1102),
                ("send", "restore", None),
                ("notice", None, 1102),
                ("end", None, None),
            ],
        )
