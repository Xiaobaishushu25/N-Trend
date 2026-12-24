"""Regression tests for TqHistoryWorker freshness and handle_kline live cache path."""
import datetime
import pathlib
import sys
import types
import unittest
from unittest.mock import patch

import pandas as pd

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))

from test_tq_execution import bridge


def make_rows(end_times):
    rows = []
    for end_str in end_times:
        end_epoch = datetime.datetime.fromisoformat(end_str).replace(
            tzinfo=datetime.timezone(datetime.timedelta(hours=8))
        ).timestamp()
        start_ns = (end_epoch - 300) * 1e9
        rows.append(
            {
                "datetime": start_ns,
                "open": 100.0,
                "high": 105.0,
                "low": 99.0,
                "close": 102.0,
                "volume": 10.0,
                "close_oi": 50.0,
            }
        )
    return pd.DataFrame(rows)


class HttpCopyTests(unittest.TestCase):
    def test_valid_tail_copies_only_requested_rows_and_is_independent(self):
        serial = pd.concat([make_rows(["2026-12-07 09:45:00"])] * 1000, ignore_index=True)
        tail = bridge._copy_http_klines(serial, 10)
        pd.testing.assert_frame_equal(tail, serial.iloc[-10:])
        self.assertLess(tail.memory_usage().sum(), serial.memory_usage().sum() / 50)
        tail.at[999, "close"] = 1.
        self.assertEqual(serial.at[999, "close"], 102.)

    def test_gap_or_forming_bar_can_still_select_earlier_valid_rows(self):
        for index in [2, 3]:
            serial = make_rows(["2026-12-07 09:45:00", "2026-12-07 09:50:00",
                                "2026-12-07 09:55:00", "2026-12-07 10:00:00"])
            serial.at[index, "close"] = float("nan")
            copy = bridge._copy_http_klines(serial, 2)
            pd.testing.assert_frame_equal(copy, serial)
            copy.at[3, "close"] = 123.
            self.assertNotEqual(serial.at[3, "close"], 123.)


class HistoryWorkerFreshness(unittest.TestCase):
    def test_cached_serial_still_pumps_wait_update_on_fetch(self):
        hw = bridge.TqHistoryWorker("offline", "")
        hw.connected = True
        serial = make_rows(["2026-12-07 09:45:00"])
        wait_calls = []

        class FakeHistoryApi:
            def get_kline_serial(self, tq_symbol, duration_seconds, data_length):
                raise AssertionError("should reuse cached serial")

            def wait_update(self, deadline=None):
                wait_calls.append(deadline)
                if len(wait_calls) == 1:
                    # Simulate a new forming 5m bar arriving via WebSocket diff
                    new_row = make_rows(["2026-12-07 10:00:00"])
                    serial.loc[len(serial)] = new_row.iloc[0]
                    return True
                return False

        hw.api = FakeHistoryApi()
        hw.klines[("KQ.m@CZCE.OI", 300)] = serial
        hw.last_used_at = bridge.time.monotonic()

        result = hw._fetch("KQ.m@CZCE.OI", 300, 1)
        self.assertGreaterEqual(len(wait_calls), 1)
        self.assertEqual(len(result), 2)
        self.assertEqual(result.iloc[-1]["datetime"], make_rows(["2026-12-07 10:00:00"]).iloc[0]["datetime"])

    def test_idle_loop_pumps_wait_update_while_session_open(self):
        hw = bridge.TqHistoryWorker("offline", "")
        hw.running = True
        hw.last_used_at = bridge.time.monotonic()
        pumps = []

        class FakeIdleApi:
            def wait_update(self, deadline=None):
                pumps.append(deadline)
                hw.running = False
                return False

            def close(self):
                pass

        hw.api = FakeIdleApi()
        hw._run()
        self.assertEqual(len(pumps), 1)


class HandleKlineRouting(unittest.IsolatedAsyncioTestCase):
    async def test_handle_kline_reads_live_worker_cache_without_touching_history_worker(self):
        w = bridge.TqDataWorker("offline", "")
        w.connected = True
        w.api = types.SimpleNamespace(
            get_kline_serial=lambda *args, **kwargs: (_ for _ in ()).throw(
                AssertionError("must not subscribe new serial on live worker")
            ),
            wait_update=lambda **kwargs: False,
        )
        key = ("KQ.m@CZCE.OI", 300)
        w.klines[key] = make_rows(["2026-12-07 09:45:00", "2026-12-07 10:00:00"])
        w.exec_cmd = lambda cmd, args, timeout=15.0: w._handle_cmd(cmd, args)

        class FailHistoryWorker:
            def fetch(self, args, timeout=15.0):
                raise AssertionError("should not hit history_worker when live worker has key")

        req = types.SimpleNamespace(query={"symbol": "OI0", "period": "5m", "count": "2"})
        with patch.object(bridge, "worker", w), patch.object(bridge, "history_worker", FailHistoryWorker()):
            resp = await bridge.handle_kline(req)

        self.assertEqual(resp.status, 200)
        import json
        body = json.loads(resp.text)
        self.assertEqual(len(body["klines"]), 2)
        self.assertEqual(body["klines"][-1]["datetime"], "2026-12-07 10:00:00")

    async def test_handle_kline_falls_back_to_history_worker_when_not_in_live_worker(self):
        w = bridge.TqDataWorker("offline", "")
        w.connected = True
        w.exec_cmd = lambda cmd, args, timeout=15.0: (_ for _ in ()).throw(
            AssertionError("should not call exec_cmd when key is absent")
        )

        called = []

        class StubHistoryWorker:
            def fetch(self, args, timeout=15.0):
                called.append(args)
                return make_rows(["2026-12-07 09:45:00"])

        req = types.SimpleNamespace(query={"symbol": "OI0", "period": "15m", "count": "1"})
        with patch.object(bridge, "worker", w), patch.object(bridge, "history_worker", StubHistoryWorker()):
            resp = await bridge.handle_kline(req)

        self.assertEqual(resp.status, 200)
        self.assertEqual(len(called), 1)
        self.assertEqual(called[0]["duration_seconds"], 900)
        self.assertTrue(called[0]["http_tail"])


if __name__ == "__main__":
    unittest.main()
