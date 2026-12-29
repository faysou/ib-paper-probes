import struct
import subprocess
import unittest

import frames
from saved_logs import TRADE, stamp, suite_text


class Wire(unittest.TestCase):
    def test_execution_frame_reports_its_price(self):
        execution = frames.bytes_field(2, TRADE.encode()) + frames.encode_varint((8 << 3) | 1)
        execution += struct.pack("<d", 1.0838)
        fields = frames.decode_order_fields(11, frames.bytes_field(3, execution))
        self.assertEqual((fields["exec_id"], fields["price"]), (TRADE, 1.0838))

    def test_text_account_summary_cancel_is_reported(self):
        suite = suite_text()
        redact = suite.split("\nredact() {", 1)[1].split("\n}\n", 1)[0]
        frame = b"\x00\x00\x00\x3f1\x001500000000\x00"
        line = f"{stamp(0)} [DEBUG] OUTAGE-001.ibapi::connection::async: -> {list(frame)}\n"
        run = subprocess.run(
            ["/bin/bash", "-c", f"redact() {{{redact}\n}}\nredact"],
            input=line,
            env={"PATH": "/usr/bin:/bin", "TWS_ACCOUNT": "DU" + "0" * 7},
            capture_output=True,
            check=True,
            text=True,
            timeout=5,
        )
        self.assertEqual(run.stdout, f"{stamp(0)} WIRE OUT account-summary-cancel req=1500000000\n")
