"""
SimNow CTP Local HTTP Bridge Service for N-Trend.
Provides fast local REST API endpoints for automated order routing, position tracking, and account querying.
Powered by openctp_ctp.
"""

import argparse
import re
import datetime
import http.server
import json
import logging
import os
import socketserver
import sys
import threading
import time
import urllib.parse
from typing import Dict, List, Optional, Any

import openctp_ctp.thosttraderapi as tdapi
try:
    import openctp_ctp.thostmduserapi as mdapi
except ImportError:
    mdapi = None

# Configure logging
# 默认 INFO。现场复现疑难问题时用 NTREND_BRIDGE_LOG_LEVEL=DEBUG 启动，
# 即可恢复逐条单合约回调，不必改代码。
logging.basicConfig(
    level=os.environ.get("NTREND_BRIDGE_LOG_LEVEL", "INFO").upper(),
    format="%(asctime)s [%(levelname)s] [CtpTrader] %(message)s",
    datefmt="%Y-%m-%d %H:%M:%S",
)
logger = logging.getLogger("CtpTrader")

SERVER_STARTED_AT = time.time()
SERVICE_NAME = "ntrend-ctp-trader"

# 认证/登录失败的错误分类。只有柜台"未就绪"这类暂时性错误可以安全重试；
# 凭据类错误（3 不合法的登录、4 用户不活跃等）重试只会增加锁号风险，必须立即停手。
TRANSIENT_AUTH_ERROR_CODES = frozenset({7, 8})  # 7=还没有初始化, 8=前置不活跃
AUTH_RETRY_INITIAL_SECONDS = 2.0
AUTH_RETRY_MAX_SECONDS = 30.0
AUTH_REQUEST_TIMEOUT_SECONDS = 15.0

# Exchange Mapping: deduce exchange by instrument prefix if not provided
EXCHANGE_PREFIX_MAP = {
    # SHFE (上期所)
    "cu": "SHFE", "al": "SHFE", "zn": "SHFE", "pb": "SHFE", "ni": "SHFE", "sn": "SHFE",
    "au": "SHFE", "ag": "SHFE", "rb": "SHFE", "wr": "SHFE", "hc": "SHFE", "ss": "SHFE",
    "bu": "SHFE", "ru": "SHFE", "sp": "SHFE", "fu": "SHFE", "br": "SHFE", "ad": "SHFE",
    # INE (能源中心)
    "sc": "INE", "nr": "INE", "lu": "INE", "bc": "INE", "ec": "INE",
    # DCE (大商所)
    "c": "DCE", "cs": "DCE", "a": "DCE", "b": "DCE", "m": "DCE", "y": "DCE",
    "p": "DCE", "fb": "DCE", "bb": "DCE", "jd": "DCE", "rr": "DCE", "l": "DCE",
    "v": "DCE", "pp": "DCE", "j": "DCE", "jm": "DCE", "i": "DCE", "eg": "DCE",
    "eb": "DCE", "pg": "DCE", "lh": "DCE",
    # CZCE (郑商所)
    "sr": "CZCE", "cf": "CZCE", "cy": "CZCE", "pm": "CZCE", "wh": "CZCE", "ri": "CZCE",
    "lr": "CZCE", "jr": "CZCE", "oi": "CZCE", "rs": "CZCE", "rm": "CZCE", "ta": "CZCE",
    "ma": "CZCE", "fg": "CZCE", "sf": "CZCE", "sm": "CZCE", "ur": "CZCE", "sa": "CZCE",
    "cz": "CZCE", "pf": "CZCE", "pk": "CZCE", "sh": "CZCE", "px": "CZCE", "ap": "CZCE",
    "cj": "CZCE",
    # CFFEX (中金所)
    "if": "CFFEX", "ih": "CFFEX", "ic": "CFFEX", "im": "CFFEX", "tf": "CFFEX", "t": "CFFEX",
    "ts": "CFFEX", "tl": "CFFEX",
    # GFEX (广期所)
    "si": "GFEX", "lc": "GFEX",
}

def guess_exchange_id(instrument_id: str) -> str:
    cleaned = instrument_id.strip().lower()
    prefix = ""
    for ch in cleaned:
        if ch.isalpha():
            prefix += ch
        else:
            break
    return EXCHANGE_PREFIX_MAP.get(prefix, "SHFE")


BEIJING_TZ = datetime.timezone(datetime.timedelta(hours=8))

def parse_ctp_timestamp(action_day: str, trading_day: str, update_time: str, update_millisec: int) -> tuple[float, str]:
    """
    Parses CTP tick time in Beijing Time (+08:00).
    Returns (unix_timestamp_seconds, iso_format_string).
    """
    now = datetime.datetime.now(BEIJING_TZ)
    day_str = action_day.strip() if action_day else ""
    has_action_day = len(day_str) == 8 and day_str.isdigit()
    if not has_action_day:
        day_str = now.strftime("%Y%m%d")
    trading_day_str = trading_day.strip() if trading_day else ""
    has_trading_day = len(trading_day_str) == 8 and trading_day_str.isdigit()

    time_str = update_time.strip() if update_time else "00:00:00"
    parts = time_str.split(":")
    if len(parts) == 3:
        try:
            hour, minute, second = int(parts[0]), int(parts[1]), int(parts[2])
        except ValueError:
            hour, minute, second = 0, 0, 0
    else:
        hour, minute, second = 0, 0, 0

    msec = int(update_millisec) if update_millisec else 0
    if msec < 0 or msec > 999:
        msec = 0

    try:
        dt = datetime.datetime(
            year=int(day_str[:4]),
            month=int(day_str[4:6]),
            day=int(day_str[6:8]),
            hour=hour,
            minute=minute,
            second=second,
            microsecond=msec * 1000,
            tzinfo=BEIJING_TZ,
        )
        # DCE/CZCE night ticks can copy TradingDay (the next business day) into
        # ActionDay. Only repair that known ambiguous shape. A distinct valid
        # ActionDay is authoritative, including delayed/replayed ticks.
        copied_trading_day = (
            has_action_day and has_trading_day and day_str == trading_day_str
        )
        clock_distance = abs(dt.timestamp() - now.timestamp())
        if copied_trading_day and 3600 < clock_distance <= 4 * 86400:
            base_date = now.date()
            candidates = []
            for offset in (-1, 0, 1):
                d = base_date + datetime.timedelta(days=offset)
                candidates.append(
                    datetime.datetime(
                        year=d.year,
                        month=d.month,
                        day=d.day,
                        hour=hour,
                        minute=minute,
                        second=second,
                        microsecond=msec * 1000,
                        tzinfo=BEIJING_TZ,
                    )
                )
            dt = min(candidates, key=lambda c: abs(c.timestamp() - now.timestamp()))
        return dt.timestamp(), dt.isoformat()
    except Exception:
        return now.timestamp(), now.isoformat()


class CtpTraderManager(tdapi.CThostFtdcTraderSpi):
    def __init__(self, config: Dict[str, Any]):
        super().__init__()
        self.config = config
        self.api = None
        self.req_id = 100
        self.order_ref_counter = 1000
        self.lock = threading.RLock()
        # Serialize submissions without holding the state lock needed by SPI callbacks.
        self._submission_lock = threading.Lock()
        self._settlement_query_lock = threading.Lock()

        # State flags
        self.is_connected = False
        self.is_authenticated = False
        self.is_logged_in = False
        self.is_ready = False
        self.login_error = None
        self.login_error_code = None
        self.trading_day = ""
        self.front_id = 0
        self.session_id = 0
        self._stop_requested = False

        # 暂时性认证/登录失败后的自动重试状态（指数退避，避免人工逐个重连）
        self._auth_retry_lock = threading.Lock()
        self._auth_retry_thread: Optional[threading.Thread] = None
        self._auth_retry_attempt = 0
        self._auth_retry_next_at = 0.0
        self._auth_retry_stopped = False
        self._transient_error_since = 0.0
        self._auth_request_pending = False
        self._auth_request_at = 0.0
        self._login_request_pending = False
        self._login_request_at = 0.0

        # Memory store
        self.account_data: Dict[str, Any] = {
            "balance": 0.0,
            "available": 0.0,
            "curr_margin": 0.0,
            "close_profit": 0.0,
            "position_profit": 0.0,
            "updated_at": 0,
        }
        # key: (instrument_id, direction)
        self.positions: Dict[str, Dict[str, Any]] = {}
        # key: order_ref
        self.orders: Dict[str, Dict[str, Any]] = {}
        # list of trades
        self.trades: List[Dict[str, Any]] = []
        # updates event queue for incremental polling
        self.update_events: List[Dict[str, Any]] = []
        self.event_counter = 0
        self._condition = threading.Condition(self.lock)
        self._query_thread = None
        self._settlement_confirmed = False
        self._pending_queries = {}
        self._inflight = None
        self._last_query_sent = 0.0
        self._query_interval = max(1.5, float(config.get("QueryIntervalSeconds", 1.5)))
        self._reconcile_interval = max(10.0, float(config.get("ReconcileSeconds", 30)))
        self._query_timeout = max(5.0, float(config.get("QueryTimeoutSeconds", 15)))
        self._synced = set()
        self._data_revision = 0
        self.positions_updated_at = 0.0
        self.sync_error = None
        self._seen_trades = set()
        self._order_versions = {}
        self._order_requests = {}
        self.last_trade_at = 0.0
        self.orders_updated_at = 0.0
        self.trades_updated_at = 0.0
        self._journal_path = config.get("OrderJournalPath")
        self._submitted_requests = {}
        if self._journal_path and os.path.exists(self._journal_path):
            with open(self._journal_path, "r", encoding="utf-8") as journal:
                self._submitted_requests = json.load(journal)

        # Instrument Metadata (price_tick, exchange_id, volume_multiple)
        self.instruments_meta: Dict[str, Dict[str, Any]] = {}
        self._metadata_path = config.get("InstrumentMetadataPath")
        if self._metadata_path and os.path.exists(self._metadata_path):
            try:
                with open(self._metadata_path, "r", encoding="utf-8") as f:
                    self.instruments_meta = json.load(f)
                    logger.info(f"已加载 {len(self.instruments_meta)} 个本地合约元数据缓存")
            except Exception as e:
                logger.warning(f"读取合约元数据缓存失败: {e}")

    def contract_specs(self, requested, refresh=False):
        """Nonblocking snapshots. Only trust completed responses from this session."""
        day = self.trading_day
        now = time.time()
        session = getattr(self, "_spec_session", None)
        rows = []
        with self._condition:
            if not self.is_logged_in or not session or not day:
                return []
            if not hasattr(self, "_spec_attempt"):
                self._spec_attempt = {}
            for inst in dict.fromkeys(requested):
                if not isinstance(inst, str) or not re.fullmatch(r"[A-Za-z]{1,8}[0-9]{3,4}", inst):
                    continue
                key = "instrument:" + inst
                meta = self.instruments_meta.get(inst, {})
                current = (meta.get("spec_session") == session and meta.get("trading_day") == day
                           and meta.get("volume_multiple_verified") and meta.get("price_tick", 0) > 0
                           and meta.get("exchange_verified") and meta.get("delivery"))
                if current:
                    rows.append(dict(meta))
                if (not current or refresh or now - meta["updated_at"] >= 3600) and (
                        now - self._spec_attempt.get(inst, 0) >= 30
                        and (self._inflight or {}).get("kind") != key):
                    self._spec_attempt[inst] = now
                    self._pending_queries.setdefault(key, time.monotonic())
            self._condition.notify_all()
        return rows

    def request_instrument_query(self, inst_id: str):
        with self._condition:
            key = f"instrument:{inst_id}"
            if key not in self._pending_queries and inst_id not in self.instruments_meta:
                self._pending_queries[key] = time.monotonic()
                self._condition.notify_all()

    def _save_instrument_metadata(self):
        if self._metadata_path:
            try:
                with open(self._metadata_path, "w", encoding="utf-8") as f:
                    json.dump(self.instruments_meta, f, indent=2, ensure_ascii=False)
            except Exception as e:
                logger.warning(f"保存合约元数据失败: {e}")

    def get_req_id(self) -> int:
        with self.lock:
            self.req_id += 1
            return self.req_id

    def get_order_ref(self) -> str:
        with self.lock:
            self.order_ref_counter += 1
            return str(self.order_ref_counter)

    def emit_event(self, event_type: str, data: Any):
        with self.lock:
            self.event_counter += 1
            evt = {
                "id": self.event_counter,
                "type": event_type,
                "data": data,
                "ts": time.time(),
            }
            self.update_events.append(evt)
            # keep max 500 events
            if len(self.update_events) > 500:
                self.update_events.pop(0)
            self._data_revision += 1
            self._condition.notify_all()

    # ── CTP SPI Callbacks ──

    def OnFrontConnected(self):
        logger.info("[交易前置] 前置机连接成功，开始穿透式认证...")
        self.is_connected = True
        self.login_error = None
        self.login_error_code = None
        self._auth_request_pending = False
        self._login_request_pending = False
        self.emit_event("connecting", {})
        self._send_authenticate()

    def _send_authenticate(self):
        """Send one authentication request; callers must ensure it is safe to do so."""
        if not self.is_connected or self.is_authenticated or self._stop_requested:
            return
        self._auth_request_pending = True
        self._auth_request_at = time.time()
        req = tdapi.CThostFtdcReqAuthenticateField()
        req.BrokerID = self.config.get("BrokerID", "9999")
        req.UserID = self.config.get("UserID", "")
        req.AppID = self.config.get("AppID", "simnow_client_test")
        req.AuthCode = self.config.get("AuthCode", "0000000000000000")
        self.api.ReqAuthenticate(req, self.get_req_id())

    def _send_login(self):
        """Send one user login request after a successful authentication."""
        if not self.is_authenticated or self.is_logged_in or self._stop_requested:
            return
        self._login_request_pending = True
        self._login_request_at = time.time()
        login_req = tdapi.CThostFtdcReqUserLoginField()
        login_req.BrokerID = self.config.get("BrokerID", "9999")
        login_req.UserID = self.config.get("UserID", "")
        login_req.Password = self.config.get("Password", "")
        self.api.ReqUserLogin(login_req, self.get_req_id())

    def OnFrontDisconnected(self, nReason: int):
        logger.warning(f"[交易前置] 前置机连接断开 (代码: {nReason})")
        self.is_connected = False
        self.is_authenticated = False
        self.is_logged_in = False
        self._auth_request_pending = False
        self._login_request_pending = False
        with self._condition:
            self.is_ready = False
            self._settlement_confirmed = False
            self._synced.clear()
            self._inflight = None
            self._pending_queries.clear()
            self._condition.notify_all()
        self.emit_event("disconnected", {"reason": nReason})

    def OnRspAuthenticate(self, pRspAuthenticateField, pRspInfo, nRequestID, bIsLast):
        self._auth_request_pending = False
        if pRspInfo and pRspInfo.ErrorID != 0:
            self.is_authenticated = False
            self._set_login_error("认证失败", pRspInfo)
            if self._is_transient_error():
                # 柜台未就绪（7 还没有初始化 / 8 前置不活跃）：前置刚重启，
                # 退避重试即可恢复，不能停在错误态等人工重连。
                logger.warning("[穿透认证] %s（暂时性错误，将自动重试）", self.login_error)
                self._start_auth_retry()
            else:
                logger.error("[穿透认证] %s（凭据类错误，停止自动重试，等待人工处理）", self.login_error)
            return
        logger.info("[穿透认证] 穿透式认证成功，开始用户登录...")
        self.is_authenticated = True
        self.login_error = None
        self.login_error_code = None
        self.emit_event("authenticated", {})
        self._send_login()

    def OnRspUserLogin(self, pRspUserLogin, pRspInfo, nRequestID, bIsLast):
        self._login_request_pending = False
        if pRspInfo and pRspInfo.ErrorID != 0:
            self.is_logged_in = False
            self._set_login_error("登录失败", pRspInfo)
            if self._is_transient_error():
                logger.warning("[用户登录] %s（暂时性错误，将自动重试）", self.login_error)
                self._start_auth_retry()
            else:
                # 凭据类错误自动重试只会增加锁号风险，必须人工确认密码后重连。
                logger.error("[用户登录] %s（凭据类错误，停止自动重试，等待人工处理）", self.login_error)
            return
        self.is_logged_in = True
        self.login_error = None
        self.login_error_code = None
        self._transient_error_since = 0.0
        self._auth_retry_attempt = 0
        self._auth_retry_next_at = 0.0
        self.emit_event("logged_in", {})
        day = str(pRspUserLogin.TradingDay)
        if self.trading_day and self.trading_day != day:
            with self.lock:
                self.orders.clear()
                self.trades.clear()
                self._seen_trades.clear()
                self._order_versions.clear()
                self._synced.clear()
                self.is_ready = False
        self.trading_day = day
        self._spec_session = time.time_ns()
        self._spec_attempt = {}
        self.front_id = int(pRspUserLogin.FrontID)
        self.session_id = int(pRspUserLogin.SessionID)
        # Initialize order_ref offset based on MaxOrderRef to prevent conflict
        try:
            max_ref = int(pRspUserLogin.MaxOrderRef)
            with self.lock:
                if max_ref >= self.order_ref_counter:
                    self.order_ref_counter = max_ref + 100
        except Exception:
            pass

        logger.info(
            f"[用户登录] 登录成功！交易日: {self.trading_day}，FrontID: {self.front_id}，SessionID: {self.session_id}，初始OrderRef: {self.order_ref_counter}"
        )
        # 确认结算单
        settle_req = tdapi.CThostFtdcSettlementInfoConfirmField()
        settle_req.BrokerID = self.config.get("BrokerID", "9999")
        settle_req.InvestorID = self.config.get("UserID", "")
        self.api.ReqSettlementInfoConfirm(settle_req, self.get_req_id())

    def _set_login_error(self, stage, info):
        message = str(info.ErrorMsg)
        for key in ("Password", "AuthCode"):
            secret = self.config.get(key)
            if secret:
                message = message.replace(secret, "[已隐藏]")
        self.login_error_code = int(info.ErrorID)
        self.login_error = f"{stage} ({self.login_error_code}): {message[:256]}"
        self.emit_event("login_error", {"message": self.login_error, "code": self.login_error_code})

    def _is_transient_error(self) -> bool:
        return self.login_error_code in TRANSIENT_AUTH_ERROR_CODES

    def _start_auth_retry(self):
        with self._auth_retry_lock:
            if self._transient_error_since <= 0:
                self._transient_error_since = time.time()
            thread = self._auth_retry_thread
            if thread is not None and thread.is_alive():
                return
            self._auth_retry_stopped = False
            self._auth_retry_thread = threading.Thread(
                target=self._auth_retry_loop,
                name="ctp-auth-retry",
                daemon=True,
            )
            self._auth_retry_thread.start()

    def _auth_retry_loop(self):
        """Retry a transient auth/login rejection with exponential backoff.

        Only CTP "not ready yet" errors (7/8) reach this loop. Credential
        rejections stay stopped on purpose: retrying them can lock the account.
        """
        delay = AUTH_RETRY_INITIAL_SECONDS
        while not self._stop_requested and not self._auth_retry_stopped:
            if self.is_logged_in:
                return
            time.sleep(delay)
            if self._stop_requested or self._auth_retry_stopped or self.is_logged_in:
                return
            now = time.time()
            # A lost response must not block retries forever.
            if self._auth_request_pending and now - self._auth_request_at > AUTH_REQUEST_TIMEOUT_SECONDS:
                self._auth_request_pending = False
            if self._login_request_pending and now - self._login_request_at > AUTH_REQUEST_TIMEOUT_SECONDS:
                self._login_request_pending = False
            if self.is_connected and not self.is_authenticated and not self._auth_request_pending:
                self._auth_retry_attempt += 1
                self._auth_retry_next_at = now + delay
                logger.info(
                    "[穿透认证] 第 %d 次自动重试（上次错误: %s，间隔 %.0fs）",
                    self._auth_retry_attempt,
                    self.login_error,
                    delay,
                )
                try:
                    self._send_authenticate()
                except Exception as e:
                    logger.warning("[穿透认证] 重试请求发送失败: %s", e)
            elif (
                self.is_connected
                and self.is_authenticated
                and not self.is_logged_in
                and not self._login_request_pending
            ):
                self._auth_retry_attempt += 1
                self._auth_retry_next_at = now + delay
                logger.info(
                    "[用户登录] 第 %d 次自动重试（上次错误: %s，间隔 %.0fs）",
                    self._auth_retry_attempt,
                    self.login_error,
                    delay,
                )
                try:
                    self._send_login()
                except Exception as e:
                    logger.warning("[用户登录] 重试请求发送失败: %s", e)
            delay = min(delay * 2, AUTH_RETRY_MAX_SECONDS)

    def _retry_snapshot(self):
        thread = self._auth_retry_thread
        pending = thread is not None and thread.is_alive() and not self.is_logged_in
        elapsed = int(time.time() - self._transient_error_since) if self._transient_error_since else 0
        return pending, self._auth_retry_attempt, elapsed

    def OnRspSettlementInfoConfirm(self, pConfirm, pRspInfo, nRequestID, bIsLast):
        if pRspInfo and pRspInfo.ErrorID != 0:
            self.sync_error = f"结算确认失败: {pRspInfo.ErrorMsg}"
            self.emit_event("sync_error", self.sync_error)
            return
        if not bIsLast:
            return
        self._settlement_confirmed = True
        logger.info("[结算确认] 开始初始化资金与持仓快照")
        self._start_periodic_query()
        self.request_sync()

    def request_sync(self, delay: float = 0.0):
        # Merge bursts without postponing the first pending refresh indefinitely.
        with self._condition:
            due = time.monotonic() + delay
            for kind in ("positions", "account", "orders", "trades"):
                self._pending_queries[kind] = min(self._pending_queries.get(kind, due), due)
            self._condition.notify_all()

    def query_account(self, force: bool = False):
        # Compatibility: force requests a refresh but never bypasses flow control.
        self._enqueue_query("account")

    def query_positions(self, force: bool = False):
        self._enqueue_query("positions")

    def _enqueue_query(self, kind):
        with self._condition:
            self._pending_queries.setdefault(kind, time.monotonic())
            self._condition.notify_all()

    def _start_periodic_query(self):
        with self._condition:
            if self._query_thread and self._query_thread.is_alive():
                return
            self._query_thread = threading.Thread(target=self._query_loop, daemon=True)
            self._query_thread.start()

    def _query_loop(self):
        next_reconcile = time.monotonic() + self._reconcile_interval
        while not self._stop_requested:
            with self._condition:
                now = time.monotonic()
                if now >= next_reconcile:
                    if self._settlement_confirmed:
                        self.request_sync()
                    next_reconcile = now + self._reconcile_interval
                if self._inflight:
                    elapsed = now - self._inflight["started"]
                    if elapsed >= self._query_timeout and not self._inflight.get("timed_out"):
                        # A timeout does not prove the CTP query has finished. Keep
                        # the slot occupied until its final response or reconnect.
                        self._inflight["timed_out"] = True
                        logger.warning(
                            "[柜台查询超时] kind=%s request_id=%s elapsed_seconds=%.3f "
                            "timeout_seconds=%.3f; 等待结束回报或重连",
                            self._inflight["kind"],
                            self._inflight["id"],
                            elapsed,
                            self._query_timeout,
                        )
                        self.sync_error = "柜台查询响应超时，等待结束回报或重连"
                        self.is_ready = False
                        self.emit_event("sync_error", self.sync_error)
                    self._condition.wait(0.5)
                    continue
                if not self.is_logged_in or not self._settlement_confirmed or not self._pending_queries:
                    self._condition.wait(0.5)
                    continue
                ready = [k for k, due_at in self._pending_queries.items() if due_at <= now]
                kind = min(ready, key=lambda k: (k.startswith("instrument:"), self._pending_queries[k])) if ready else min(self._pending_queries, key=self._pending_queries.get)
                due = max(self._pending_queries[kind], self._last_query_sent + self._query_interval)
                if now < due:
                    self._condition.wait(min(due - now, 0.5))
                    continue
                del self._pending_queries[kind]
                req_id = self.get_req_id()
                self._inflight = {"id": req_id, "kind": kind, "spec_session": getattr(self, "_spec_session", None), "started": now, "rows": {}, "error": None,
                                  "revision": self._data_revision}
                self._last_query_sent = now
            # Native CTP calls can wait for a callback thread. SPI callbacks also
            # need self.lock, so entering the SDK under that lock can deadlock
            # both threads while the SDK spins on its own internal lock.
            try:
                if kind == "account":
                    req = tdapi.CThostFtdcQryTradingAccountField()
                    send = self.api.ReqQryTradingAccount
                elif kind == "positions":
                    req = tdapi.CThostFtdcQryInvestorPositionField()
                    send = self.api.ReqQryInvestorPosition
                elif kind == "orders":
                    req = tdapi.CThostFtdcQryOrderField()
                    send = self.api.ReqQryOrder
                elif kind == "trades":
                    req = tdapi.CThostFtdcQryTradeField()
                    send = self.api.ReqQryTrade
                elif kind.startswith("instrument:"):
                    inst_id = kind.split(":", 1)[1]
                    req = tdapi.CThostFtdcQryInstrumentField()
                    req.InstrumentID = inst_id
                    send = self.api.ReqQryInstrument
                else:
                    req = tdapi.CThostFtdcQryTradeField()
                    send = self.api.ReqQryTrade
                if not kind.startswith("instrument:"):
                    req.BrokerID = self.config.get("BrokerID", "9999")
                    req.InvestorID = self.config.get("UserID", "")
                ret = send(req, req_id)
                if ret != 0:
                    with self._condition:
                        self._finish_query(req_id, f"{kind} 查询发送失败: {ret}")
            except Exception as exc:
                with self._condition:
                    self._finish_query(req_id, str(exc))

    def _finish_query(self, req_id, error=None):
        # Caller holds the shared RLock; stale responses cannot modify snapshots.
        query = self._inflight
        if not query or query["id"] != req_id:
            return
        kind = query["kind"]
        error = error or query["error"]
        self._inflight = None
        if error:
            self.sync_error = error
            self.is_ready = False
            self._pending_queries[kind] = time.monotonic() + max(3.0, self._query_interval)
            logger.warning("[同步失败] %s", error)
            self.emit_event("sync_error", error)
        else:
            if kind == "positions":
                self.positions = query["rows"]
                self.positions_updated_at = time.time()
                self.emit_event("positions", self._positions_payload())
                if g_md_mgr and g_md_mgr.is_logged_in:
                    pos_symbols = list({p["instrument_id"] for p in self.positions.values() if p.get("position", 0) > 0})
                    if pos_symbols:
                        g_md_mgr.subscribe(pos_symbols)
            elif kind == "orders":
                for ref, record in query["rows"].items():
                    if self._order_versions.get(ref, 0) <= query["revision"]:
                        self.orders[ref] = record
                self.orders_updated_at = time.time()
                self.emit_event("orders", list(self.orders.values()))
            elif kind == "trades":
                for record in query["rows"].values():
                    self._merge_trade(record)
                self.trades_updated_at = time.time()
                self.emit_event("trades", self.trades)
            elif kind.startswith("instrument:"):
                # Metadata is recorded in OnRspQryInstrument
                pass
            elif query["rows"]:
                self.account_data = query["rows"]
                self.emit_event("account", self.account_data)
            else:
                self._pending_queries[kind] = time.monotonic() + 3.0
                self.sync_error = "资金查询返回空结果"
                self.is_ready = False
                self.emit_event("sync_error", self.sync_error)
                self._condition.notify_all()
                return
            if not kind.startswith("instrument:"):
                self._synced.add(kind)
            pending_core = [k for k in self._pending_queries if not k.startswith("instrument:")]
            if {"account", "positions", "orders", "trades"}.issubset(self._synced) and not pending_core:
                self.sync_error = None
                self.is_ready = True
                self.emit_event("ready", {"trading_day": self.trading_day})
        self._condition.notify_all()

    def OnRspError(self, pRspInfo, nRequestID, bIsLast):
        if pRspInfo and pRspInfo.ErrorID:
            with self._condition:
                query = self._inflight
                if query and query["id"] == nRequestID:
                    query["error"] = f"柜台查询错误 [{pRspInfo.ErrorID}]: {pRspInfo.ErrorMsg}"
                    if bIsLast:
                        self._finish_query(nRequestID)
                elif nRequestID in self._order_requests:
                    self._record_order_error(self._order_requests[nRequestID], f"柜台拒单 [{pRspInfo.ErrorID}]: {pRspInfo.ErrorMsg}")

    def OnRspQryTradingAccount(self, pAccount, pRspInfo, nRequestID, bIsLast):
        with self._condition:
            query = self._inflight
            if not query or query["id"] != nRequestID or query["kind"] != "account":
                return
            if pRspInfo and pRspInfo.ErrorID:
                query["error"] = f"资金查询错误 [{pRspInfo.ErrorID}]: {pRspInfo.ErrorMsg}"
            elif pAccount and str(getattr(pAccount, "CurrencyID", "CNY")) in ("", "CNY"):
                balance = float(pAccount.Balance)
                margin = float(pAccount.CurrMargin)
                query["rows"] = {
                    "account_id": self.config.get("UserID", ""),
                    "pre_balance": float(pAccount.PreBalance),
                    "balance": balance, "available": float(pAccount.Available),
                    "curr_margin": margin, "margin": margin,
                    "close_profit": float(pAccount.CloseProfit),
                    "position_profit": float(pAccount.PositionProfit),
                    "commission": float(pAccount.Commission),
                    "trading_day": str(getattr(pAccount, "TradingDay", "") or self.trading_day),
                    "risk_ratio": margin / balance if balance > 0 else 0.0,
                    "updated_at": time.time(),
                }
            if bIsLast:
                self._finish_query(nRequestID)

    def OnRspQryInvestorPosition(self, pPosition, pRspInfo, nRequestID, bIsLast):
        with self._condition:
            query = self._inflight
            if not query or query["id"] != nRequestID or query["kind"] != "positions":
                return
            if pRspInfo and pRspInfo.ErrorID:
                query["error"] = f"持仓查询错误 [{pRspInfo.ErrorID}]: {pRspInfo.ErrorMsg}"
            elif pPosition and pPosition.Position > 0:
                inst = str(pPosition.InstrumentID)
                direction = "buy" if pPosition.PosiDirection == tdapi.THOST_FTDC_PD_Long else "sell"
                key = f"{inst}_{direction}"
                row = query["rows"].setdefault(key, {
                    "instrument_id": inst, "direction": direction,
                    "position": 0, "yd_position": 0, "today_position": 0,
                    "open_cost": 0.0, "position_cost": 0.0,
                    "position_profit": 0.0, "margin": 0.0,
                })
                volume = int(pPosition.Position)
                today = min(volume, max(0, int(pPosition.TodayPosition)))
                row["position"] += volume
                row["today_position"] += today
                # YdPosition is a historical field; use the current remaining lots.
                row["yd_position"] += volume - today
                row["open_cost"] += float(pPosition.OpenCost)
                row["position_cost"] += float(pPosition.PositionCost)
                row["position_profit"] += float(pPosition.PositionProfit)
                row["margin"] += float(pPosition.UseMargin)
            if bIsLast:
                self._finish_query(nRequestID)

    def health_snapshot(self):
        with self.lock:
            retry_pending, retry_attempt, retry_elapsed = self._retry_snapshot()
            return {
                "service": SERVICE_NAME, "healthy": self.is_ready,
                "pid": os.getpid(), "uptime": time.time() - SERVER_STARTED_AT,
                "connected": self.is_connected, "authenticated": self.is_authenticated,
                "logged_in": self.is_logged_in, "ready": self.is_ready,
                "login_error": self.login_error, "login_error_code": self.login_error_code,
                "settlement_confirmed": self._settlement_confirmed,
                "trading_day": self.trading_day,
                "broker_id": self.config.get("BrokerID"), "user_id": self.config.get("UserID"),
                "account_id": self.config.get("UserID"),
                "account_updated_at": self.account_data.get("updated_at", 0),
                "positions_updated_at": self.positions_updated_at,
                "orders_updated_at": self.orders_updated_at,
                "trades_updated_at": self.trades_updated_at,
                "sync_pending": bool(self._pending_queries or self._inflight),
                "sync_error": self.sync_error,
                "retry_pending": retry_pending,
                "retry_attempt": retry_attempt,
                "retry_elapsed_seconds": retry_elapsed,
            }

    def _verified_volume_multiple(self, inst_id: str) -> Optional[int]:
        meta = self.instruments_meta.get(inst_id)
        if not meta:
            lower = inst_id.lower()
            for k, v in list(self.instruments_meta.items()):
                if k.lower() == lower:
                    meta = v
                    break
        if not meta or meta.get("volume_multiple_verified") is not True:
            return None
        mult = meta.get("volume_multiple")
        if isinstance(mult, bool) or not isinstance(mult, (int, float)):
            return None
        parsed = int(mult)
        return parsed if parsed > 0 else None

    def _positions_payload(self) -> List[Dict[str, Any]]:
        rows = []
        for pos in self.positions.values():
            item = dict(pos)
            mult = self._verified_volume_multiple(item.get("instrument_id", ""))
            if mult is not None:
                item["volume_multiple"] = mult
            else:
                item.pop("volume_multiple", None)
            rows.append(item)
        return rows

    def stream_snapshot(self):
        with self.lock:
            return {"health": self.health_snapshot(), "account": dict(self.account_data),
                    "broker_positions": self._positions_payload(), "revision": self._data_revision,
                    "orders": list(self.orders.values()), "trades": list(self.trades), "last_trade_at": self.last_trade_at}

    def stop(self):
        self._auth_retry_stopped = True
        with self._condition:
            self._stop_requested = True
            self._condition.notify_all()
        if self._query_thread:
            self._query_thread.join(timeout=2.0)
        if self._auth_retry_thread:
            self._auth_retry_thread.join(timeout=1.0)

    # ── 报单状态回报 ──
    def _order_record(self, pOrder):
        if not pOrder:
            return
        ref = str(pOrder.OrderRef)
        inst = str(pOrder.InstrumentID)
        status_map = {
            tdapi.THOST_FTDC_OST_AllTraded: "all_traded",
            tdapi.THOST_FTDC_OST_PartTradedQueueing: "part_traded",
            tdapi.THOST_FTDC_OST_PartTradedNotQueueing: "part_traded_canceled",
            tdapi.THOST_FTDC_OST_NoTradeQueueing: "queueing",
            tdapi.THOST_FTDC_OST_NoTradeNotQueueing: "canceled",
            tdapi.THOST_FTDC_OST_Canceled: "canceled",
            tdapi.THOST_FTDC_OST_Touched: "touched",
            tdapi.THOST_FTDC_OST_Unknown: "unknown",
        }
        status_code = status_map.get(pOrder.OrderStatus, "unknown")
        if getattr(pOrder, "OrderSubmitStatus", None) == getattr(tdapi, "THOST_FTDC_OSS_InsertRejected", "4"):
            status_code = "rejected"
        dir_str = "buy" if pOrder.Direction == tdapi.THOST_FTDC_D_Buy else "sell"
        offset_map = {
            tdapi.THOST_FTDC_OF_Open: "open",
            tdapi.THOST_FTDC_OF_Close: "close",
            tdapi.THOST_FTDC_OF_CloseToday: "close_today",
            tdapi.THOST_FTDC_OF_CloseYesterday: "close_yesterday",
        }
        offset_str = offset_map.get(str(pOrder.CombOffsetFlag)[:1], "unknown")

        order_record = {
            "order_ref": ref,
            "instrument_id": inst,
            "exchange_id": str(pOrder.ExchangeID),
            "front_id": int(pOrder.FrontID),
            "session_id": int(pOrder.SessionID),
            "order_sys_id": str(pOrder.OrderSysID).strip(),
            "direction": dir_str,
            "offset": offset_str,
            "limit_price": float(pOrder.LimitPrice),
            "volume_total_original": int(pOrder.VolumeTotalOriginal),
            "volume_traded": int(pOrder.VolumeTraded),
            "volume_total": int(pOrder.VolumeTotal),
            "status": status_code,
            "status_msg": str(pOrder.StatusMsg),
            "insert_time": str(pOrder.InsertTime),
            "update_time": str(pOrder.UpdateTime),
        }
        return order_record

    def OnRtnOrder(self, pOrder):
        if not pOrder:
            return
        record = self._order_record(pOrder)
        with self.lock:
            self.orders[record["order_ref"]] = record
            self._order_versions[record["order_ref"]] = self._data_revision + 1
        self.request_sync(delay=0.5)
        self.emit_event("order_update", record)

    def OnRspQryOrder(self, pOrder, pRspInfo, nRequestID, bIsLast):
        with self._condition:
            query = self._inflight
            if not query or query["id"] != nRequestID or query["kind"] != "orders":
                return
            if pRspInfo and pRspInfo.ErrorID:
                query["error"] = f"委托查询失败: {pRspInfo.ErrorMsg}"
            elif pOrder:
                record = self._order_record(pOrder)
                query["rows"][record["order_ref"]] = record
            if bIsLast:
                self._finish_query(nRequestID)

    # ── 成交回报 ──
    def _trade_record(self, pTrade):
        if not pTrade:
            return
        inst = str(pTrade.InstrumentID)
        ref = str(pTrade.OrderRef)
        dir_str = "buy" if pTrade.Direction == tdapi.THOST_FTDC_D_Buy else "sell"
        offset_map = {
            tdapi.THOST_FTDC_OF_Open: "open",
            tdapi.THOST_FTDC_OF_Close: "close",
            tdapi.THOST_FTDC_OF_CloseToday: "close_today",
            tdapi.THOST_FTDC_OF_CloseYesterday: "close_yesterday",
        }
        offset_str = offset_map.get(pTrade.OffsetFlag, "unknown")
        trade_record = {
            "trade_id": str(pTrade.TradeID),
            "order_ref": ref,
            "instrument_id": inst,
            "exchange_id": str(pTrade.ExchangeID),
            "direction": dir_str,
            "offset": offset_str,
            "price": float(pTrade.Price),
            "volume": int(pTrade.Volume),
            "trade_time": str(pTrade.TradeTime),
            "trade_date": str(pTrade.TradeDate),
            "trading_day": str(getattr(pTrade, "TradingDay", "") or pTrade.TradeDate),
        }
        return trade_record

    def _merge_trade(self, record):
        key = (record.get("trading_day") or record["trade_date"], record["exchange_id"], record["trade_id"], record["instrument_id"], record["direction"])
        if key in self._seen_trades:
            return False
        self._seen_trades.add(key)
        self.trades.append(record)
        return True

    def OnRtnTrade(self, pTrade):
        if not pTrade:
            return
        record = self._trade_record(pTrade)
        with self.lock:
            if not self._merge_trade(record):
                return
            self.last_trade_at = time.time()
        self.request_sync(delay=0.5)
        self.emit_event("trade", record)
        if g_md_mgr and g_md_mgr.is_logged_in and pTrade and getattr(pTrade, "InstrumentID", None):
            g_md_mgr.subscribe([str(pTrade.InstrumentID).strip()])

    def OnRspQryTrade(self, pTrade, pRspInfo, nRequestID, bIsLast):
        with self._condition:
            query = self._inflight
            if not query or query["id"] != nRequestID or query["kind"] != "trades":
                return
            if pRspInfo and pRspInfo.ErrorID:
                query["error"] = f"成交查询失败: {pRspInfo.ErrorMsg}"
            elif pTrade:
                record = self._trade_record(pTrade)
                key = (record.get("trading_day") or record["trade_date"], record["exchange_id"], record["trade_id"], record["instrument_id"], record["direction"])
                query["rows"][key] = record
            if bIsLast:
                self._finish_query(nRequestID)

    def OnRspQryInstrument(self, pInstrument, pRspInfo, nRequestID, bIsLast):
        with self._condition:
            query = self._inflight
            if not query or query["id"] != nRequestID or not query["kind"].startswith("instrument"):
                return
            if pRspInfo and pRspInfo.ErrorID:
                query["error"] = f"合约查询失败: {pRspInfo.ErrorMsg}"
            elif pInstrument and getattr(pInstrument, "InstrumentID", None):
                inst_id = str(pInstrument.InstrumentID).strip()
                price_tick = float(getattr(pInstrument, "PriceTick", 0.0) or 0.0)
                exchange_id = str(getattr(pInstrument, "ExchangeID", "") or guess_exchange_id(inst_id)).strip()
                raw_mult = getattr(pInstrument, "VolumeMultiple", None)
                try:
                    parsed_mult = int(raw_mult) if raw_mult is not None else 0
                except (TypeError, ValueError):
                    parsed_mult = 0
                vol_mult = parsed_mult if parsed_mult > 0 else None
                meta = {
                    "instrument_id": inst_id,
                    "exchange_id": exchange_id,
                    "price_tick": price_tick,
                    "volume_multiple": vol_mult,
                    "volume_multiple_verified": vol_mult is not None,
                    "exchange_verified": bool(str(getattr(pInstrument, "ExchangeID", "") or "").strip()),
                    "trading_day": self.trading_day,
                    "spec_session": query.get("spec_session"),
                    "delivery": int(getattr(pInstrument, "DeliveryYear", 0) or 0) * 100 + int(getattr(pInstrument, "DeliveryMonth", 0) or 0),
                    "product": str(getattr(pInstrument, "ProductID", "") or "").strip(),
                    "expire_date": str(getattr(pInstrument, "ExpireDate", "") or ""),
                    "open_date": str(getattr(pInstrument, "OpenDate", "") or ""),
                    "is_trading": bool(getattr(pInstrument, "IsTrading", False)),
                    "min_limit": int(getattr(pInstrument, "MinLimitOrderVolume", 0) or 0),
                    "max_limit": int(getattr(pInstrument, "MaxLimitOrderVolume", 0) or 0),
                    "updated_at": time.time(),
                }
                if query["kind"].split(":", 1)[-1].lower() == inst_id.lower():
                    query["spec_result"] = meta
            if bIsLast and not query.get("error") and query.get("spec_result"):
                meta = query["spec_result"]
                inst_id = meta["instrument_id"]
                self.instruments_meta[inst_id] = meta
                if g_md_mgr:
                    g_md_mgr.instruments_meta[inst_id] = meta
                self._save_instrument_metadata()
            if bIsLast:
                self._finish_query(nRequestID)

    def _record_order_error(self, pInputOrder, msg):
        if not pInputOrder:
            return
        ref = str(pInputOrder.OrderRef)
        with self.lock:
            record = dict(self.orders.get(ref, {}))
            record.update(order_ref=ref, instrument_id=str(pInputOrder.InstrumentID),
                          status="rejected", status_msg=msg, volume_traded=record.get("volume_traded", 0))
            self.orders[ref] = record
            self._order_versions[ref] = self._data_revision + 1
        self.emit_event("order_error", record)
        # A rejected opening order can exhaust capital. Refresh funds before the
        # executor decides whether the signal can resume; quotes are not funds.
        self.request_sync(delay=0.5)

    def OnRspOrderInsert(self, pInputOrder, pRspInfo, nRequestID, bIsLast):
        if pRspInfo and pRspInfo.ErrorID != 0:
            msg = f"柜台拒绝报单 [{pRspInfo.ErrorID}]: {pRspInfo.ErrorMsg}"
            logger.error(f"[错误] {msg}")
            ref = str(pInputOrder.OrderRef) if pInputOrder else ""
            self._record_order_error(pInputOrder, msg)

    def OnErrRtnOrderInsert(self, pInputOrder, pRspInfo):
        if pRspInfo and pRspInfo.ErrorID != 0:
            msg = f"交易所拒绝报单 [{pRspInfo.ErrorID}]: {pRspInfo.ErrorMsg}"
            logger.error(f"[错误] {msg}")
            ref = str(pInputOrder.OrderRef) if pInputOrder else ""
            self._record_order_error(pInputOrder, msg)

    def OnRspOrderAction(self, pInputOrderAction, pRspInfo, nRequestID, bIsLast):
        if pRspInfo and pRspInfo.ErrorID != 0:
            msg = f"柜台拒绝撤单 [{pRspInfo.ErrorID}]: {pRspInfo.ErrorMsg}"
            logger.error(f"[撤单错误] {msg}")
            ref = str(getattr(pInputOrderAction, "OrderRef", "") or "").strip() if pInputOrderAction else ""
            if ref:
                with self.lock:
                    if ref in self.orders:
                        self.orders[ref]["status_msg"] = msg
                        self._order_versions[ref] = self._data_revision + 1
                        self.emit_event("order_error", self.orders[ref])
            self.request_sync(delay=0.1)

    def OnErrRtnOrderAction(self, pOrderAction, pRspInfo):
        if pRspInfo and pRspInfo.ErrorID != 0:
            msg = f"交易所拒绝撤单 [{pRspInfo.ErrorID}]: {pRspInfo.ErrorMsg}"
            logger.error(f"[撤单错误] {msg}")
            ref = str(getattr(pOrderAction, "OrderRef", "") or "").strip() if pOrderAction else ""
            if ref:
                with self.lock:
                    if ref in self.orders:
                        self.orders[ref]["status_msg"] = msg
                        self._order_versions[ref] = self._data_revision + 1
                        self.emit_event("order_error", self.orders[ref])
            self.request_sync(delay=0.1)

    # ── 下单方法 ──
    def _save_journal(self):
        if not self._journal_path:
            return
        temp = self._journal_path + ".tmp"
        with open(temp, "w", encoding="utf-8") as file:
            json.dump(self._submitted_requests, file, ensure_ascii=False)
            file.flush()
            os.fsync(file.fileno())
        os.replace(temp, self._journal_path)

    def send_order(self, instrument_id, direction, offset, price, volume, exchange_id=None, custom_ref=None):
        with self._submission_lock:
            with self.lock:
                fingerprint = json.dumps([instrument_id, direction, offset, price, volume, exchange_id])
                if custom_ref and custom_ref in self._submitted_requests:
                    old = self._submitted_requests[custom_ref]
                    if old["fingerprint"] != fingerprint:
                        return {"success": False, "msg": "委托标识已用于不同报单参数"}
                    return old["result"]
                if custom_ref:
                    self._submitted_requests[custom_ref] = {"fingerprint": fingerprint, "result": {
                        "success": True, "order_ref": custom_ref, "msg": "提交结果待查询确认，不能重复提交"}}
                    try:
                        self._save_journal()  # Before any call which could reach the counter.
                    except OSError as exc:
                        self._submitted_requests.pop(custom_ref, None)
                        return {"success": False, "order_ref": custom_ref, "msg": f"委托日志保存失败，未提交: {exc}"}
            result = self._send_order(instrument_id, direction, offset, price, volume, exchange_id, custom_ref)
            with self.lock:
                if custom_ref:
                    self._submitted_requests[custom_ref]["result"] = result
                    try:
                        self._save_journal()
                    except OSError:
                        logger.exception("报单结果保存失败；初始提交意图仍保留，禁止盲目重报")
            return result

    def submission_journal(self, order_refs):
        """Return durable evidence about whether custom order refs reached this bridge."""
        with self.lock:
            numeric_refs = sorted(
                int(ref) for ref in self._submitted_requests
                if str(ref).isdigit()
            )
            lower = numeric_refs[0] if numeric_refs else None
            upper = numeric_refs[-1] if numeric_refs else None
            records = {}
            for raw_ref in order_refs:
                ref = str(raw_ref).strip()
                record = self._submitted_requests.get(ref)
                numeric = int(ref) if ref.isdigit() else None
                records[ref] = {
                    "found": record is not None,
                    # A request that failed before reaching this bridge is normally
                    # the next local sequence number, so it cannot be inside the
                    # journal's closed range. Accept only a small forward tail;
                    # larger gaps may indicate a replaced/reset journal.
                    "covered": numeric is not None and lower is not None
                    and lower <= numeric <= upper + 100,
                    "predates_journal": numeric is not None and lower is not None
                    and numeric < lower,
                    "result": record.get("result") if record else None,
                }
            return {
                "journal_count": len(self._submitted_requests),
                "min_order_ref": str(lower) if lower is not None else None,
                "max_order_ref": str(upper) if upper is not None else None,
                "records": records,
            }

    def _send_order(self, *args, **kwargs):
        with self.lock:
            prepared = self._prepare_order(*args, **kwargs)
        if isinstance(prepared, dict):
            return prepared
        req, req_id, order_ref, inst, exch, c_offset, c_dir, volume, price = prepared
        res = self.api.ReqOrderInsert(req, req_id)
        offset_label = "开仓" if c_offset == tdapi.THOST_FTDC_OF_Open else "平仓"
        dir_label = "买" if c_dir == tdapi.THOST_FTDC_D_Buy else "卖"
        logger.info(
            f"[发送委托] -> {offset_label}{dir_label} {inst} {volume}手 @ {price:.1f} (OrderRef: {order_ref}, Exch: {exch})，调用返回码: {res}"
        )
        if res == 0:
            return {"success": True, "order_ref": order_ref, "msg": "报单已发送到柜台"}
        return {"success": False, "order_ref": order_ref, "msg": f"报单提交失败 (错误码: {res})"}

    def _prepare_order(
        self,
        instrument_id: str,
        direction: str,  # "buy" or "sell"
        offset: str,     # "open", "close", "close_today", "auto"
        price: float,
        volume: int,
        exchange_id: Optional[str] = None,
        custom_ref: Optional[str] = None,
    ):
        if not self.is_ready:
            return {"success": False, "msg": "CTP交易前置未就绪 (尚未登录或结算单未确认)"}

        inst = instrument_id.strip()
        exch = exchange_id or guess_exchange_id(inst)
        order_ref = custom_ref or self.get_order_ref()
        if custom_ref:
            self.order_ref_counter = max(self.order_ref_counter, int(custom_ref))

        # 处理开平方向
        c_dir = tdapi.THOST_FTDC_D_Buy if direction.lower() == "buy" else tdapi.THOST_FTDC_D_Sell

        # 智能平仓推导
        c_offset = tdapi.THOST_FTDC_OF_Open
        if offset.lower() == "open":
            c_offset = tdapi.THOST_FTDC_OF_Open
        elif offset.lower() == "close_today":
            c_offset = tdapi.THOST_FTDC_OF_CloseToday
        elif offset.lower() == "close":
            c_offset = tdapi.THOST_FTDC_OF_Close
        elif offset.lower() == "auto":
            if self.positions_updated_at <= self.last_trade_at:
                return {"success": False, "order_ref": order_ref, "msg": "等待成交后的柜台持仓同步，未提交平仓"}
            # 上期所 (SHFE) 与 能源中心 (INE) 区分平今仓与平昨仓
            if exch in ("SHFE", "INE"):
                # 查询该合约持仓：如果持有今仓，优先平今仓
                pos_key = f"{inst}_{'sell' if direction.lower() == 'buy' else 'buy'}"
                pos = self.positions.get(pos_key)
                if pos and pos.get("today_position", 0) > 0:
                    c_offset = tdapi.THOST_FTDC_OF_CloseToday
                    volume = min(volume, int(pos["today_position"]))
                else:
                    c_offset = tdapi.THOST_FTDC_OF_Close
            else:
                c_offset = tdapi.THOST_FTDC_OF_Close

        req = tdapi.CThostFtdcInputOrderField()
        req.BrokerID = self.config.get("BrokerID", "9999")
        req.InvestorID = self.config.get("UserID", "")
        req.UserID = self.config.get("UserID", "")
        req.InstrumentID = inst
        req.ExchangeID = exch
        req.OrderRef = order_ref

        req.OrderPriceType = tdapi.THOST_FTDC_OPT_LimitPrice
        req.Direction = c_dir
        req.CombOffsetFlag = c_offset
        req.CombHedgeFlag = tdapi.THOST_FTDC_HF_Speculation

        req.LimitPrice = float(price)
        req.VolumeTotalOriginal = int(volume)

        req.TimeCondition = tdapi.THOST_FTDC_TC_GFD
        req.VolumeCondition = tdapi.THOST_FTDC_VC_AV
        req.MinVolume = 1
        req.ContingentCondition = tdapi.THOST_FTDC_CC_Immediately
        req.StopPrice = 0.0
        req.ForceCloseReason = tdapi.THOST_FTDC_FCC_NotForceClose
        req.IsAutoSuspend = 0
        req.UserForceClose = 0

        req_id = self.get_req_id()
        self._order_requests[req_id] = req
        return req, req_id, order_ref, inst, exch, c_offset, c_dir, volume, price

    def cancel_order(
        self,
        order_ref: str,
        instrument_id: str,
        exchange_id: Optional[str] = None,
        front_id: Optional[int] = None,
        session_id: Optional[int] = None,
    ) -> Dict[str, Any]:
        # A stale/failed snapshot must not prevent cancelling a live order.
        if not self.is_logged_in or not self._settlement_confirmed:
            return {"success": False, "msg": "CTP交易连接未就绪"}
        req = tdapi.CThostFtdcInputOrderActionField()
        req.BrokerID = self.config.get("BrokerID", "9999")
        req.InvestorID = self.config.get("UserID", "")
        req.UserID = self.config.get("UserID", "")
        req.OrderRef = order_ref
        req.InstrumentID = instrument_id
        req.ExchangeID = exchange_id or guess_exchange_id(instrument_id)
        known = self.orders.get(order_ref, {})
        req.FrontID = front_id if front_id is not None else known.get("front_id", self.front_id)
        req.SessionID = session_id if session_id is not None else known.get("session_id", self.session_id)
        # CTP 撤单规范：使用 (OrderRef, FrontID, SessionID) 定位当前会话订单时，OrderSysID 必须为空字符串。
        # 严禁传入 order_sys_id，否则在大商所(DCE)和郑商所(CZCE)会触发字段冲突被柜台直接拒绝。
        req.OrderSysID = ""
        req.ActionFlag = tdapi.THOST_FTDC_AF_Delete
        res = self.api.ReqOrderAction(req, self.get_req_id())
        logger.info(f"[撤单请求] 撤销 OrderRef: {order_ref} ({instrument_id})，返回值: {res}")
        if res == 0:
            return {"success": True, "msg": "撤单指令已发送"}
        else:
            return {"success": False, "msg": f"撤单指令失败 (错误码: {res})"}


# ── 日志折叠与订阅风暴计数 ──
#
# 背景：单合约订阅成功回调与 HTTP 访问日志在正常运行时也是高频的，逐条输出会
# 淹没 journald；但"订阅量本身异常"又是排查柜台限流/重复订阅的唯一证据。
# 因此这里按两条规则处理：
#   1. 只折叠"成功且高频"的读路径，写路径（报单/撤单/结算）与任何 4xx/5xx 逐条保留；
#   2. 被折叠的量不丢弃，按分钟汇总成一行带 count，风暴仍能从汇总里看出来。

# 每分钟请求数低于该阈值时不做折叠，保持逐条可读。
ACCESS_AGGREGATE_MIN_COUNT = 30
# 逐条保留的写路径：单笔委托必须可追溯，不能折叠。
ACCESS_ALWAYS_VERBOSE = frozenset({
    "/order/insert", "/order/cancel", "/settlement/query",
})
# 每分钟下发合约条目数超过 max(订阅数*比率, 下限) 即判定为订阅风暴。
SUB_CHURN_WARN_RATIO = 3.0
SUB_CHURN_WARN_MIN_CONTRACTS = 60


class HttpAccessAggregator:
    """把高频成功访问折叠成每分钟一行；异常与低频访问保持逐条。"""

    def __init__(self, window_secs: float = 60.0):
        self.window_secs = window_secs
        self._lock = threading.Lock()
        self._buckets: Dict[str, Dict[str, float]] = {}
        self._started = time.time()
        self._flusher: Optional[threading.Thread] = None

    def observe(self, path: str, status: int, elapsed_ms: float = 0.0) -> None:
        with self._lock:
            bucket = self._buckets.setdefault(
                path, {"count": 0.0, "errors": 0.0, "total_ms": 0.0, "max_ms": 0.0}
            )
            bucket["count"] += 1
            if status >= 400:
                bucket["errors"] += 1
            bucket["total_ms"] += elapsed_ms
            bucket["max_ms"] = max(bucket["max_ms"], elapsed_ms)
            start_flusher = self._flusher is None
            if start_flusher:
                self._flusher = threading.Thread(
                    target=self._run, name="ctp-access-flush", daemon=True
                )
        if start_flusher:
            self._flusher.start()

    def _run(self) -> None:
        while True:
            time.sleep(self.window_secs)
            self.flush()

    def flush(self, now: Optional[float] = None) -> None:
        now = time.time() if now is None else now
        with self._lock:
            if now - self._started < self.window_secs:
                return
            buckets, self._buckets = self._buckets, {}
            self._started = now
        for path, bucket in sorted(buckets.items()):
            count = int(bucket["count"])
            errors = int(bucket["errors"])
            if count < ACCESS_AGGREGATE_MIN_COUNT:
                logger.info("HTTP %s count=%d errors=%d", path, count, errors)
                continue
            logger.info(
                "HTTP_SUMMARY path=%s count=%d errors=%d avg_ms=%.1f max_ms=%.0f",
                path,
                count,
                errors,
                bucket["total_ms"] / count,
                bucket["max_ms"],
            )


class SubscriptionChurn:
    """按分钟统计真正发往 CTP 的订阅量。

    单合约回调已降为 DEBUG，若再没有这个计数器，重复订阅在日志里就彻底不可见了。
    这里分别记录"实际下发"与"被幂等跳过"，用来区分两种完全不同的故障：
    上游重复调用（skipped 涨）和桥接真的重复下发（sent 涨）。

    告警必须自带量级：只写"远超"没法判断严重程度，因此阈值、倍数、每秒速率
    和进程累计下发量都直接写在同一条日志里。
    """

    def __init__(self, window_secs: float = 60.0):
        self.window_secs = window_secs
        self._lock = threading.Lock()
        self.total_batches = 0
        self.total_sent = 0
        self.total_callbacks = 0
        self._reset(time.time())

    def _reset(self, now: float) -> None:
        self._started = now
        self.batches = 0
        self.sent = 0
        self.skipped = 0
        self.callbacks = 0
        self._callback_symbols: set = set()

    def observe_request(self, sent: int, skipped: int = 0) -> None:
        if not sent and not skipped:
            return
        with self._lock:
            if sent:
                self.batches += 1
                self.sent += sent
                self.total_batches += 1
                self.total_sent += sent
            self.skipped += skipped

    def observe_callback(self, instrument: str) -> None:
        with self._lock:
            self.callbacks += 1
            self.total_callbacks += 1
            if instrument:
                self._callback_symbols.add(str(instrument).upper())

    def tick(
        self, subscribed: int = 0, now: Optional[float] = None
    ) -> Optional[tuple]:
        """到窗口边界时返回 (level, message)，否则返回 None。"""
        now = time.time() if now is None else now
        with self._lock:
            if now - self._started < self.window_secs:
                return None
            batches, sent, skipped = self.batches, self.sent, self.skipped
            callbacks = self.callbacks
            unique = len(self._callback_symbols)
            total_batches, total_sent = self.total_batches, self.total_sent
            self._reset(now)
        if not (batches or callbacks or skipped):
            return None
        baseline = max(int(subscribed), 1)
        ratio = sent / baseline
        rate = sent / max(self.window_secs, 1.0)
        threshold = max(
            SUB_CHURN_WARN_MIN_CONTRACTS, int(baseline * SUB_CHURN_WARN_RATIO)
        )
        window = int(self.window_secs)
        details = (
            f"window={window}s batches={batches} sent={sent} skipped={skipped} "
            f"callbacks={callbacks} unique_contracts={unique} "
            f"subscribed={baseline} ratio={ratio:.1f} rate={rate:.1f}/s "
            f"total_sent={total_sent} total_batches={total_batches}"
        )
        if sent < threshold:
            return ("INFO", f"[SUB_CHURN] {details}")
        # 告警正文必须能直接读出量级：多少条、每秒多少、是订阅集合的几倍、超阈值多少。
        headline = (
            f"{window}s 内下发 {sent} 条合约（{rate:.1f} 条/秒），"
            f"为当前订阅集合({baseline} 个)的 {ratio:.1f} 倍，"
            f"超阈值 {threshold} 条共 {sent - threshold} 条"
        )
        return (
            "WARNING",
            f"[SUB_CHURN] 订阅风暴：{headline} | batches={batches} sent={sent} "
            f"skipped={skipped} callbacks={callbacks} unique_contracts={unique} "
            f"subscribed={baseline} total_sent={total_sent} "
            f"total_batches={total_batches}",
        )


HTTP_ACCESS = HttpAccessAggregator()
SUB_CHURN = SubscriptionChurn()


def _sub_churn_reporter() -> None:
    """每分钟把订阅量写一行；只在有订阅活动时输出。"""
    while True:
        time.sleep(1.0)
        manager = g_md_mgr
        subscribed = len(manager.subscribed_symbols) if manager else 0
        result = SUB_CHURN.tick(subscribed)
        if result is None:
            continue
        level, message = result
        if level == "WARNING":
            logger.warning(message)
        else:
            logger.info(message)


# ── CTP Market Data Manager ──

class CtpMdManager(mdapi.CThostFtdcMdSpi if mdapi else object):
    def __init__(self, config: Dict[str, Any]):
        if mdapi:
            super().__init__()
        self.config = config
        self.api = None
        self.req_id = 2000
        self.lock = threading.RLock()

        self.is_connected = False
        self.is_logged_in = False
        self.subscribed_symbols: set = set()
        self.instruments_meta: Dict[str, Dict[str, Any]] = {}

        # Stream session & ring buffer (capacity 5000)
        self.stream_id = f"ctpmd_{int(time.time())}_{os.getpid()}"
        self.seq_id = 0
        self.ring_buffer: List[Dict[str, Any]] = []
        self.max_buffer_size = 5000
        self.ring_buffer_lock = threading.Lock()
        self.ring_buffer_cond = threading.Condition(self.ring_buffer_lock)
        self._stop_requested = False
        self.last_tick_time = 0.0
        # 逐合约遥测：订阅时刻、本地接收时刻、交易所时间戳、序号与累计条数。
        # 只回答"这个合约有没有新行情"，不再用全局 last_tick_time 代表整条流。
        self.instrument_state: Dict[str, Dict[str, Any]] = {}

    def get_req_id(self) -> int:
        with self.lock:
            self.req_id += 1
            return self.req_id

    def stop(self):
        self._stop_requested = True
        with self.ring_buffer_cond:
            self.ring_buffer_cond.notify_all()

    def emit_status_event(self, status: str, extra: Optional[Dict[str, Any]] = None):
        with self.ring_buffer_cond:
            self.seq_id += 1
            evt = {
                "seq_id": self.seq_id,
                "stream_id": self.stream_id,
                "type": "md_status",
                "status": status,
                "timestamp": time.time(),
            }
            if extra:
                evt.update(extra)
            self.ring_buffer.append(evt)
            if len(self.ring_buffer) > self.max_buffer_size:
                self.ring_buffer.pop(0)
            self.ring_buffer_cond.notify_all()

    def OnFrontConnected(self):
        logger.info("[行情前置] 行情前置连接成功，正在登录行情...")
        self.is_connected = True
        if not self.api or not mdapi:
            return
        req = mdapi.CThostFtdcReqUserLoginField()
        req.BrokerID = self.config.get("BrokerID", "")
        req.UserID = self.config.get("UserID", "")
        req.Password = self.config.get("Password", "")
        self.api.ReqUserLogin(req, self.get_req_id())

    def OnFrontDisconnected(self, nReason: int):
        logger.warning(f"[行情前置] 行情前置连接断开 (代码: {nReason})")
        self.is_connected = False
        self.is_logged_in = False
        self.emit_status_event("disconnected", {"reason": nReason})

    def OnRspUserLogin(self, pRspUserLogin, pRspInfo, nRequestID, bIsLast):
        if pRspInfo and pRspInfo.ErrorID != 0:
            logger.error(f"[行情登录] 行情登录失败 ({pRspInfo.ErrorID}): {pRspInfo.ErrorMsg}")
            self.is_logged_in = False
            self.emit_status_event("login_error", {
                "error_id": pRspInfo.ErrorID,
                "error_msg": str(pRspInfo.ErrorMsg),
            })
            return
        trading_day = getattr(pRspUserLogin, "TradingDay", "") if pRspUserLogin else ""
        logger.info(f"[行情登录] 行情登录成功，交易日: {trading_day}")
        self.is_logged_in = True
        self.emit_status_event("logged_in", {"trading_day": str(trading_day)})
        with self.lock:
            if self.subscribed_symbols and self.api:
                symbols_list = list(self.subscribed_symbols)
                logger.info(f"[行情重连] 自动恢复订阅 {len(symbols_list)} 个合约: {symbols_list}")
                encoded = [s.encode("utf-8") for s in symbols_list]
                self.api.SubscribeMarketData(encoded, len(encoded))
                # 重连恢复同样是一次真实下发，必须计入订阅量，否则风暴会漏报。
                SUB_CHURN.observe_request(len(symbols_list))

    def OnRspSubMarketData(self, pSpecificInstrument, pRspInfo, nRequestID, bIsLast):
        inst = getattr(pSpecificInstrument, "InstrumentID", "") if pSpecificInstrument else ""
        SUB_CHURN.observe_callback(inst)
        if pRspInfo and pRspInfo.ErrorID != 0:
            logger.warning(f"[行情订阅] 订阅合约 {inst} 失败 ({pRspInfo.ErrorID}): {pRspInfo.ErrorMsg}")
        else:
            # A batch already has one INFO summary. Per-instrument callbacks are
            # intentionally DEBUG-only so a broker replay cannot flood journald.
            logger.debug(f"[行情订阅] 订阅合约 {inst} 成功")

    def OnRspUnSubMarketData(self, pSpecificInstrument, pRspInfo, nRequestID, bIsLast):
        inst = getattr(pSpecificInstrument, "InstrumentID", "") if pSpecificInstrument else ""
        logger.debug(f"[行情退订] 退订合约 {inst} 成功")

    def _meta_for(self, inst_id: str) -> Dict[str, Any]:
        meta = self.instruments_meta.get(inst_id)
        if meta:
            return meta
        lower = inst_id.lower()
        upper = inst_id.upper()
        meta = self.instruments_meta.get(lower) or self.instruments_meta.get(upper)
        if meta:
            return meta
        for k, v in list(self.instruments_meta.items()):
            if k.lower() == lower:
                return v
        return {}

    def OnRtnDepthMarketData(self, pDepthMarketData):
        if not pDepthMarketData:
            return
        inst_id = str(getattr(pDepthMarketData, "InstrumentID", "")).strip()
        if not inst_id:
            return

        last_price = float(getattr(pDepthMarketData, "LastPrice", 0.0) or 0.0)
        volume = int(getattr(pDepthMarketData, "Volume", 0) or 0)
        turnover = float(getattr(pDepthMarketData, "Turnover", 0.0) or 0.0)
        open_interest = float(getattr(pDepthMarketData, "OpenInterest", 0.0) or 0.0)
        bid_price1 = float(getattr(pDepthMarketData, "BidPrice1", 0.0) or 0.0)
        bid_volume1 = int(getattr(pDepthMarketData, "BidVolume1", 0) or 0)
        ask_price1 = float(getattr(pDepthMarketData, "AskPrice1", 0.0) or 0.0)
        ask_volume1 = int(getattr(pDepthMarketData, "AskVolume1", 0) or 0)
        upper_limit = float(getattr(pDepthMarketData, "UpperLimitPrice", 0.0) or 0.0)
        lower_limit = float(getattr(pDepthMarketData, "LowerLimitPrice", 0.0) or 0.0)

        # Sanitize abnormal values
        if upper_limit > 1e10 or upper_limit <= 0.0:
            upper_limit = 0.0
        if lower_limit > 1e10 or lower_limit <= 0.0:
            lower_limit = 0.0
        if bid_price1 > 1e10 or bid_price1 <= 0.0:
            bid_price1 = 0.0
            bid_volume1 = 0
        if ask_price1 > 1e10 or ask_price1 <= 0.0:
            ask_price1 = 0.0
            ask_volume1 = 0
        if last_price > 1e10 or last_price < 0.0:
            last_price = 0.0

        action_day = str(getattr(pDepthMarketData, "ActionDay", "") or "").strip()
        trading_day = str(getattr(pDepthMarketData, "TradingDay", "") or "").strip()
        update_time = str(getattr(pDepthMarketData, "UpdateTime", "") or "00:00:00").strip()
        update_millisec = int(getattr(pDepthMarketData, "UpdateMillisec", 0) or 0)

        ts, dt_str = parse_ctp_timestamp(action_day, trading_day, update_time, update_millisec)

        meta = self._meta_for(inst_id)
        exchange_id = meta.get("exchange_id") or str(getattr(pDepthMarketData, "ExchangeID", "") or guess_exchange_id(inst_id)).strip()
        price_tick = float(meta.get("price_tick", 0.0) or 0.0)

        tick = {
            "type": "tick",
            "instrument_id": inst_id,
            "exchange_id": exchange_id,
            "last_price": last_price,
            "volume": volume,
            "turnover": turnover,
            "open_interest": open_interest,
            "bid_price1": bid_price1,
            "bid_volume1": bid_volume1,
            "ask_price1": ask_price1,
            "ask_volume1": ask_volume1,
            "upper_limit_price": upper_limit,
            "lower_limit_price": lower_limit,
            "price_tick": price_tick,
            "action_day": action_day,
            "trading_day": trading_day,
            "update_time": update_time,
            "update_millisec": update_millisec,
            "datetime": dt_str,
            "timestamp": ts,
            "recv_time": time.time(),
        }

        with self.ring_buffer_cond:
            self.seq_id += 1
            tick["seq_id"] = self.seq_id
            tick["stream_id"] = self.stream_id
            self.ring_buffer.append(tick)
            if len(self.ring_buffer) > self.max_buffer_size:
                self.ring_buffer.pop(0)
            self.last_tick_time = time.time()
            self._record_instrument_state(inst_id, exchange_id, tick)
            self.ring_buffer_cond.notify_all()

    def _record_instrument_state(self, inst_id: str, exchange_id: str, tick: Dict[str, Any]) -> None:
        """在入环形缓冲区之前记录该合约的遥测（调用方必须持有 ring_buffer_cond）。

        基线是"订阅前那份状态"，所以 subscribed_at 只在订阅时写一次；
        这里只推进 last_recv_at / last_exchange_ts / seq / count。
        """
        key = inst_id.upper()
        state = self.instrument_state.get(key)
        if state is None:
            state = {
                "id": inst_id,
                "exchange": exchange_id,
                "subscribed_at": float(tick.get("recv_time", 0.0) or 0.0),
                "last_recv_at": 0.0,
                "last_exchange_ts": 0.0,
                "last_volume": 0.0,
                "last_price": 0.0,
                "seq": 0,
                "count": 0,
            }
            self.instrument_state[key] = state
        if exchange_id:
            state["exchange"] = exchange_id
        state["last_recv_at"] = float(tick.get("recv_time", 0.0) or 0.0)
        state["last_exchange_ts"] = float(tick.get("timestamp", 0.0) or 0.0)
        state["last_volume"] = float(tick.get("volume", 0.0) or 0.0)
        state["last_price"] = float(tick.get("last_price", 0.0) or 0.0)
        state["seq"] = int(tick.get("seq_id", 0) or 0)
        state["count"] = int(state.get("count", 0)) + 1

    def _wire_symbol(self, symbol: str) -> str:
        """把合约还原成 CTP 标准写法。

        CTP 的 InstrumentID 大小写随交易所而定：郑商所/中金所是大写
        （MA701、IF2701），上期所/大商所/能源中心/广期所是小写（fu2701、
        pp2701、sc2701、si2701）。国泰实盘对写法严格校验——写法不对时
        SubscribeMarketData 照样返回 ErrorID=0，但一个 tick 都不推。

        优先用 OnRspQryInstrument 返回的精确 instrument_id；元数据尚未查到
        时按交易所前缀推断。混排写法一律不保留。
        """
        raw = str(symbol).strip()
        if not raw:
            return raw
        meta = self._meta_for(raw) or {}
        exact = str(meta.get("instrument_id") or "").strip()
        if exact:
            return exact
        exchange = str(meta.get("exchange_id") or guess_exchange_id(raw)).strip().upper()
        if exchange in ("CZCE", "CFFEX"):
            return raw.upper()
        return raw.lower()

    def subscribe(self, symbols: List[str]) -> bool:
        if not symbols:
            return True
        with self.lock:
            current = {s.upper(): s for s in self.subscribed_symbols}
            symbols_to_sub = []
            stale = []
            skipped = 0
            for raw in symbols:
                symbol = str(raw).strip()
                if not symbol:
                    skipped += 1
                    continue
                wire = self._wire_symbol(symbol)
                key = wire.upper()
                old = current.get(key)
                if old is not None:
                    if old == wire:
                        skipped += 1
                        continue
                    # 同合约但写法不规范（例如 8770 里残留的 "FU2701"）：
                    # 先退订旧写法再重订，否则 CTP 侧会留下两条订阅。
                    # 退订返回码不可预期，失败不阻塞新订阅。
                    stale.append(old)
                current[key] = wire
                symbols_to_sub.append(wire)

            if stale:
                for s in stale:
                    self.subscribed_symbols.discard(s)
                if self.is_logged_in and self.api:
                    encoded_old = [s.encode("utf-8") for s in stale]
                    try:
                        self.api.UnSubscribeMarketData(encoded_old, len(encoded_old))
                        logger.info(f"[行情订阅] 退订不规范写法 {stale}，将按标准写法重订")
                    except Exception as exc:  # noqa: BLE001 - 退订失败不应影响订阅
                        logger.warning(f"[行情订阅] 退订不规范写法失败（忽略）: {exc}")

            # subscribe() is the idempotency boundary for every caller: the
            # periodic position reconciliation, trade callback and Rust SSE
            # reconnect path are all allowed to repeat their desired set.
            if not symbols_to_sub:
                SUB_CHURN.observe_request(0, skipped)
                return True
            for s in symbols_to_sub:
                self.subscribed_symbols.add(s)
                if not self._meta_for(s) and g_trader_mgr:
                    g_trader_mgr.request_instrument_query(s)
            self._mark_subscribed(symbols_to_sub)
            if self.is_logged_in and self.api:
                encoded = [s.encode("utf-8") for s in symbols_to_sub]
                ret = self.api.SubscribeMarketData(encoded, len(encoded))
                SUB_CHURN.observe_request(len(symbols_to_sub), skipped)
                logger.info(f"[行情订阅] 订阅合约 {symbols_to_sub}，返回码: {ret}")
                if ret != 0:
                    # The SDK rejected the request synchronously. Keep these
                    # absent so the next reconciliation can retry safely.
                    for s in symbols_to_sub:
                        self.subscribed_symbols.discard(s)
                return ret == 0
        return True

    def _mark_subscribed(self, symbols: List[str]) -> None:
        """订阅（含重新订阅）时刷新基线时刻；不重置已有遥测。

        重新订阅**不能**清掉 last_exchange_ts / count：那份状态正是探测端
        用来判断"比我订阅前更新了吗"的基线。清掉它等于把陈旧快照重新变成基线。
        """
        now = time.time()
        with self.ring_buffer_cond:
            for raw in symbols:
                inst = str(raw).strip()
                if not inst:
                    continue
                key = inst.upper()
                state = self.instrument_state.get(key)
                if state is None:
                    meta = self._meta_for(inst) or {}
                    state = {
                        "id": inst,
                        "exchange": str(meta.get("exchange_id", "") or ""),
                        "subscribed_at": now,
                        "last_recv_at": 0.0,
                        "last_exchange_ts": 0.0,
                        "last_volume": 0.0,
                        "last_price": 0.0,
                        "seq": 0,
                        "count": 0,
                    }
                    self.instrument_state[key] = state
                state["subscribed_at"] = now
            # 遥测只服务"最近关心过"的合约；换月/滚动不能让它无界增长。
            if len(self.instrument_state) > 2000:
                ordered = sorted(
                    self.instrument_state.items(),
                    key=lambda item: item[1].get("last_recv_at", 0.0),
                    reverse=True,
                )
                self.instrument_state = dict(ordered[:2000])

    def unsubscribe(self, symbols: List[str]) -> bool:
        if not symbols:
            return True
        with self.lock:
            existing = {s.upper(): s for s in self.subscribed_symbols}
            symbols_to_unsub = []
            seen = set()
            for raw in symbols:
                key = str(raw).strip().upper()
                if not key or key in seen or key not in existing:
                    continue
                seen.add(key)
                symbols_to_unsub.append(existing[key])
            if not symbols_to_unsub:
                return True
            for s in symbols_to_unsub:
                self.subscribed_symbols.discard(s)
            if self.is_logged_in and self.api:
                encoded = [s.encode("utf-8") for s in symbols_to_unsub]
                ret = self.api.UnSubscribeMarketData(encoded, len(encoded))
                logger.info(f"[退订行情] 退订合约 {symbols_to_unsub}，返回码: {ret}")
                return ret == 0
        return True

    def get_ticks(self, stream_id: str, after_id: int, limit: int = 500) -> Dict[str, Any]:
        with self.ring_buffer_lock:
            gap = False
            if stream_id and stream_id != self.stream_id:
                gap = True
            elif after_id > 0 and len(self.ring_buffer) > 0:
                oldest_seq = self.ring_buffer[0]["seq_id"]
                if after_id < oldest_seq - 1:
                    gap = True

            events = []
            for evt in self.ring_buffer:
                if evt["seq_id"] > after_id:
                    events.append(evt)
                    if len(events) >= limit:
                        break

            return {
                "stream_id": self.stream_id,
                "latest_seq_id": self.seq_id,
                "gap": gap,
                "events": events,
            }

    def get_health(self) -> Dict[str, Any]:
        with self.lock:
            with self.ring_buffer_lock:
                return {
                    "connected": self.is_connected,
                    "logged_in": self.is_logged_in,
                    "stream_id": self.stream_id,
                    "latest_seq_id": self.seq_id,
                    "buffer_size": len(self.ring_buffer),
                    "subscribed_count": len(self.subscribed_symbols),
                    "subscribed": list(self.subscribed_symbols),
                    "last_tick_time": self.last_tick_time,
                    # full = 具备逐合约遥测，可参与自动选源；legacy 缺少 instruments。
                    "capability": "full",
                    "instruments": self._instrument_health(),
                }

    def _instrument_health(self) -> List[Dict[str, Any]]:
        """全部已订阅合约的遥测快照（调用方必须持有 ring_buffer_lock）。

        不做时间窗过滤：把"从未收到"和"最后一次在何时"分开才能判断缺哪个合约。
        """
        subscribed = {s.upper(): s for s in self.subscribed_symbols}
        rows: List[Dict[str, Any]] = []
        for key, raw in subscribed.items():
            state = self.instrument_state.get(key) or {}
            rows.append({
                "id": raw,
                "exchange": str(state.get("exchange", "") or ""),
                "subscribed_at": float(state.get("subscribed_at", 0.0) or 0.0),
                "last_recv_at": float(state.get("last_recv_at", 0.0) or 0.0),
                "last_exchange_ts": float(state.get("last_exchange_ts", 0.0) or 0.0),
                "last_volume": float(state.get("last_volume", 0.0) or 0.0),
                "last_price": float(state.get("last_price", 0.0) or 0.0),
                "seq": int(state.get("seq", 0) or 0),
                "count": int(state.get("count", 0) or 0),
            })
        rows.sort(key=lambda row: row["id"].upper())
        return rows


# ── HTTP Server Request Handler ──
g_trader_mgr: Optional[CtpTraderManager] = None
g_md_mgr: Optional[CtpMdManager] = None

class CtpHttpHandler(http.server.BaseHTTPRequestHandler):
    def log_message(self, fmt, *args):
        # 探活折叠、正常读写按分钟汇总；任何 4xx/5xx 与写路径仍然逐条留证。
        path = urllib.parse.urlparse(getattr(self, "path", "")).path
        try:
            status = int(args[1]) if len(args) > 1 else 0
        except (TypeError, ValueError):
            status = 0
        if status >= 400:
            logger.warning("HTTP %s -> %s", path or "-", fmt % args)
            return
        if path in ("/health", "/market/health"):
            return
        if path in ACCESS_ALWAYS_VERBOSE or logger.isEnabledFor(logging.DEBUG):
            logger.info("HTTP %s - %s", path or "-", fmt % args)
            return
        HTTP_ACCESS.observe(path or "-", status)

    def _send_json(self, status_code: int, data: Any):
        body = json.dumps(data, ensure_ascii=False).encode("utf-8")
        self.send_response(status_code)
        self.send_header("Content-Type", "application/json; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Access-Control-Allow-Origin", "*")
        self.send_header("Access-Control-Allow-Methods", "GET, POST, OPTIONS")
        self.send_header("Access-Control-Allow-Headers", "Content-Type")
        self.end_headers()
        self.wfile.write(body)

    def do_OPTIONS(self):
        self.send_response(204)
        self.send_header("Access-Control-Allow-Origin", "*")
        self.send_header("Access-Control-Allow-Methods", "GET, POST, OPTIONS")
        self.send_header("Access-Control-Allow-Headers", "Content-Type")
        self.end_headers()

    def do_GET(self):
        global g_trader_mgr, g_md_mgr
        path = self.path.split("?")[0]

        if path.startswith("/market/"):
            if not g_md_mgr:
                return self._send_json(503, {"error": "CTP Market Data manager not initialized"})
            if path == "/market/health":
                return self._send_json(200, g_md_mgr.get_health())
            elif path == "/market/ticks":
                params = urllib.parse.parse_qs(urllib.parse.urlparse(self.path).query)
                stream_id = params.get("stream_id", [""])[0]
                after_id = int(params.get("after_id", [0])[0]) if params.get("after_id") else 0
                limit = int(params.get("limit", [500])[0]) if params.get("limit") else 500
                return self._send_json(200, g_md_mgr.get_ticks(stream_id, after_id, limit))
            elif path == "/market/events":
                return self._handle_market_events()
            else:
                return self._send_json(404, {"error": f"Unknown market GET endpoint: {path}"})

        if not g_trader_mgr:
            return self._send_json(500, {"error": "Trader manager not initialized"})

        if path == "/events":
            # SSE stays on loopback. Each message is a full snapshot, so reconnects
            # and slow consumers recover without replaying a truncated event log.
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream; charset=utf-8")
            self.send_header("Cache-Control", "no-cache")
            self.send_header("X-Accel-Buffering", "no")
            self.end_headers()
            revision = -1
            try:
                self.connection.settimeout(20)
                while not g_trader_mgr._stop_requested:
                    with g_trader_mgr._condition:
                        if revision == g_trader_mgr._data_revision:
                            g_trader_mgr._condition.wait_for(
                                lambda: g_trader_mgr._stop_requested or revision != g_trader_mgr._data_revision,
                                timeout=15,
                            )
                        if g_trader_mgr._stop_requested:
                            break
                        snapshot = g_trader_mgr.stream_snapshot()
                        revision = snapshot["revision"]
                    data = json.dumps(snapshot, ensure_ascii=False)
                    self.wfile.write(("data: " + data + "\n\n").encode("utf-8"))
                    self.wfile.flush()
            except (BrokenPipeError, ConnectionResetError, OSError):
                pass
            return
        elif path == "/snapshot":
            return self._send_json(200, g_trader_mgr.stream_snapshot())
        elif path == "/health":
            return self._send_json(200, g_trader_mgr.health_snapshot())
        elif path == "/account":
            return self._send_json(200, g_trader_mgr.account_data)
        elif path == "/positions":
            with g_trader_mgr.lock:
                return self._send_json(200, g_trader_mgr._positions_payload())
        elif path == "/orders":
            with g_trader_mgr.lock:
                return self._send_json(200, list(g_trader_mgr.orders.values()))
        elif path == "/trades":
            with g_trader_mgr.lock:
                return self._send_json(200, g_trader_mgr.trades[-100:])
        elif path == "/updates":
            # parse ?since=ID
            since_id = 0
            if "?" in self.path:
                try:
                    query = self.path.split("?")[1]
                    for param in query.split("&"):
                        if param.startswith("since="):
                            since_id = int(param.split("=")[1])
                except Exception:
                    pass
            with g_trader_mgr.lock:
                new_events = [e for e in g_trader_mgr.update_events if e["id"] > since_id]
                return self._send_json(200, {"events": new_events, "last_id": g_trader_mgr.event_counter})
        else:
            return self._send_json(404, {"error": f"Unknown endpoint: {path}"})

    def _handle_market_events(self):
        global g_md_mgr
        params = urllib.parse.parse_qs(urllib.parse.urlparse(self.path).query)
        stream_id = params.get("stream_id", [""])[0]
        tail = params.get("tail", ["0"])[0] in ("1", "true", "True")
        after_id = int(params.get("after_id", [0])[0]) if params.get("after_id") else 0

        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream; charset=utf-8")
        self.send_header("Cache-Control", "no-cache")
        self.send_header("X-Accel-Buffering", "no")
        self.send_header("Access-Control-Allow-Origin", "*")
        self.end_headers()

        last_seq = after_id
        try:
            self.connection.settimeout(20)
            with g_md_mgr.ring_buffer_lock:
                if stream_id and stream_id != g_md_mgr.stream_id:
                    gap_evt = json.dumps({
                        "type": "gap",
                        "stream_id": g_md_mgr.stream_id,
                        "reason": "stream_id_mismatch",
                    })
                    self.wfile.write(("data: " + gap_evt + "\n\n").encode("utf-8"))
                    self.wfile.flush()
                    return
                if tail:
                    last_seq = g_md_mgr.seq_id
                elif last_seq > 0 and len(g_md_mgr.ring_buffer) > 0:
                    oldest_seq = g_md_mgr.ring_buffer[0]["seq_id"]
                    if last_seq < oldest_seq - 1:
                        gap_evt = json.dumps({
                            "type": "gap",
                            "stream_id": g_md_mgr.stream_id,
                            "reason": "ring_buffer_overflow",
                            "oldest_seq": oldest_seq,
                        })
                        self.wfile.write(("data: " + gap_evt + "\n\n").encode("utf-8"))
                        self.wfile.flush()
                        return

            while not g_md_mgr._stop_requested:
                events_to_send = []
                with g_md_mgr.ring_buffer_cond:
                    for evt in g_md_mgr.ring_buffer:
                        if evt["seq_id"] > last_seq:
                            events_to_send.append(evt)
                    if not events_to_send:
                        g_md_mgr.ring_buffer_cond.wait(timeout=10.0)
                        if g_md_mgr._stop_requested:
                            break
                        for evt in g_md_mgr.ring_buffer:
                            if evt["seq_id"] > last_seq:
                                events_to_send.append(evt)

                if events_to_send:
                    for evt in events_to_send:
                        data = json.dumps(evt, ensure_ascii=False)
                        self.wfile.write(("data: " + data + "\n\n").encode("utf-8"))
                        last_seq = evt["seq_id"]
                    self.wfile.flush()
                else:
                    self.wfile.write(b": keepalive\n\n")
                    self.wfile.flush()
        except (BrokenPipeError, ConnectionResetError, OSError):
            pass
        return

    def do_POST(self):
        global g_trader_mgr, g_md_mgr

        content_length = int(self.headers.get("Content-Length", 0))
        body = self.rfile.read(content_length) if content_length > 0 else b"{}"
        try:
            params = json.loads(body.decode("utf-8")) if body else {}
        except Exception as e:
            return self._send_json(400, {"error": f"Invalid JSON payload: {e}"})

        path = self.path.split("?")[0]
        if path.startswith("/market/"):
            if not g_md_mgr:
                return self._send_json(503, {"error": "CTP Market Data manager not initialized"})
            if path == "/market/subscribe":
                symbols = params.get("symbols", [])
                if not isinstance(symbols, list):
                    return self._send_json(400, {"error": "symbols must be a list"})
                ok = g_md_mgr.subscribe(symbols)
                return self._send_json(200, {"success": ok, "subscribed": list(g_md_mgr.subscribed_symbols)})
            elif path == "/market/unsubscribe":
                symbols = params.get("symbols", [])
                if not isinstance(symbols, list):
                    return self._send_json(400, {"error": "symbols must be a list"})
                ok = g_md_mgr.unsubscribe(symbols)
                return self._send_json(200, {"success": ok, "subscribed": list(g_md_mgr.subscribed_symbols)})
            else:
                return self._send_json(404, {"error": f"Unknown market POST endpoint: {path}"})

        if not g_trader_mgr:
            return self._send_json(500, {"error": "Trader manager not initialized"})

        expected_broker = self.headers.get("X-Ntrend-Broker")
        expected_user = self.headers.get("X-Ntrend-User")
        if ((expected_broker is not None and expected_broker != str(g_trader_mgr.config.get("BrokerID", "")))
                or (expected_user is not None and expected_user != str(g_trader_mgr.config.get("UserID", "")))):
            return self._send_json(409, {"success": False, "msg": "Account identity mismatch"})

        path = self.path.split("?")[0]
        if path == "/instrument/specs":
            if not expected_broker or not expected_user or not g_trader_mgr.is_logged_in:
                return self._send_json(409, {"status": "retry"})
            ids = params.get("instruments")
            if not isinstance(ids, list) or len(ids) > 512 or not all(isinstance(i, str) for i in ids):
                return self._send_json(400, {"error": "invalid instruments"})
            extra = list(g_md_mgr.subscribed_symbols.copy()) if g_md_mgr else []
            rows = g_trader_mgr.contract_specs(ids + extra, params.get("refresh") is True)
            return self._send_json(200, {"rows": rows, "day": g_trader_mgr.trading_day,
                                        "sim": expected_broker == "9999"})
        if path == "/settlement/query":
            if not expected_broker or not expected_user or not g_trader_mgr.is_logged_in:
                return self._send_json(409, {"status": "retry"})
            from ctp_settlement import day_key, query_settlement
            try:
                trading_day = day_key(params.get("trading_day", ""))
            except (ValueError, TypeError):
                return self._send_json(400, {"status": "invalid_date"})
            if trading_day > g_trader_mgr.trading_day:
                return self._send_json(409, {"status": "retry"})
            if not g_trader_mgr._settlement_query_lock.acquire(blocking=False):
                return self._send_json(429, {"status": "retry"})
            try:
                result = query_settlement(g_trader_mgr.config, trading_day)
            except Exception:
                logger.warning("[结算查询] 独立查询失败")
                result = {"status": "retry"}
            finally:
                g_trader_mgr._settlement_query_lock.release()
            return self._send_json(200, result)
        if path == "/order/submissions/query":
            refs = params.get("order_refs", [])
            if not isinstance(refs, list) or not refs or len(refs) > 100:
                return self._send_json(400, {"error": "order_refs must contain 1-100 refs"})
            return self._send_json(200, g_trader_mgr.submission_journal(refs))
        if path == "/order/insert":
            inst = params.get("instrument_id")
            dir_str = params.get("direction")
            offset_str = params.get("offset", "auto")
            price = float(params.get("price", 0.0))
            vol = int(params.get("volume", 1))
            exchange = params.get("exchange_id")
            ref = params.get("order_ref")

            if not inst or not dir_str or price <= 0.0 or vol <= 0:
                return self._send_json(400, {"error": "Missing or invalid order parameters"})

            res = g_trader_mgr.send_order(
                instrument_id=inst,
                direction=dir_str,
                offset=offset_str,
                price=price,
                volume=vol,
                exchange_id=exchange,
                custom_ref=ref,
            )
            return self._send_json(200, res)

        elif path == "/order/cancel":
            ref = params.get("order_ref")
            inst = params.get("instrument_id")
            exch = params.get("exchange_id")
            if not ref or not inst:
                return self._send_json(400, {"error": "Missing order_ref or instrument_id"})
            res = g_trader_mgr.cancel_order(order_ref=ref, instrument_id=inst, exchange_id=exch)
            return self._send_json(200, res)

        elif path == "/emergency/cancel_all":
            # 撤销所有排队中订单
            canceled_count = 0
            with g_trader_mgr.lock:
                orders = [(ref, dict(info)) for ref, info in g_trader_mgr.orders.items()]
            for ref, ord_info in orders:
                if ord_info.get("status") in ("queueing", "part_traded"):
                    g_trader_mgr.cancel_order(
                        order_ref=ref,
                        instrument_id=ord_info["instrument_id"],
                        exchange_id=ord_info.get("exchange_id"),
                    )
                    canceled_count += 1
            return self._send_json(200, {"success": True, "canceled_count": canceled_count})

        elif path == "/emergency/close_all":
            # 一键全平所有持仓
            closed_orders = []
            with g_trader_mgr.lock:
                positions = [dict(p) for p in g_trader_mgr.positions.values()]
            for pos in positions:
                inst = pos["instrument_id"]
                vol = pos["position"]
                if vol <= 0:
                    continue
                # 如果持有多头，平仓为卖平；如果持有空头，平仓为买平
                close_dir = "sell" if pos["direction"] == "buy" else "buy"
                # 以涨跌停/超滑点对价平仓
                price = pos["open_cost"] # 参考价，实际可由客户端传入最新价
                res = g_trader_mgr.send_order(
                    instrument_id=inst,
                    direction=close_dir,
                    offset="auto",
                    price=price,
                    volume=vol,
                )
                closed_orders.append({"instrument_id": inst, "result": res})
            return self._send_json(200, {"success": True, "closed_orders": closed_orders})

        elif path == "/sync":
            g_trader_mgr.request_sync()
            return self._send_json(200, {"success": True, "msg": "Sync requested"})

        else:
            return self._send_json(404, {"error": f"Unknown POST endpoint: {path}"})


def _parent_is_alive(parent_pid):
    if os.name == "nt":
        # Windows os.kill(pid, 0) terminates the process; use a read-only handle.
        import ctypes
        from ctypes import wintypes
        kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
        kernel32.OpenProcess.argtypes = (wintypes.DWORD, wintypes.BOOL, wintypes.DWORD)
        kernel32.OpenProcess.restype = wintypes.HANDLE
        kernel32.WaitForSingleObject.argtypes = (wintypes.HANDLE, wintypes.DWORD)
        kernel32.WaitForSingleObject.restype = wintypes.DWORD
        kernel32.CloseHandle.argtypes = (wintypes.HANDLE,)
        kernel32.CloseHandle.restype = wintypes.BOOL
        handle = kernel32.OpenProcess(0x00100000, False, parent_pid)
        if not handle:
            return False
        try:
            return kernel32.WaitForSingleObject(handle, 0) == 0x00000102
        finally:
            kernel32.CloseHandle(handle)
    try:
        os.kill(parent_pid, 0)
        return True
    except PermissionError:
        return True
    except ProcessLookupError:
        return False


def _watch_parent(parent_pid):
    while True:
        time.sleep(2)
        if not _parent_is_alive(parent_pid):
            logger.warning("Parent process %d exited; terminating CTP bridge", parent_pid)
            os._exit(0)
            return


def main():
    parser = argparse.ArgumentParser(description="SimNow CTP Local HTTP Bridge")
    parser.add_argument("--port", type=int, default=8766, help="HTTP service port (default: 8766)")
    parser.add_argument("--config", type=str, default="", help="Path to config JSON")
    parser.add_argument("--flow-dir", type=str, default="", help="Isolated account flow and order journal directory")
    parser.add_argument("--parent-pid", type=int, default=0, help="Owning backend PID; exit when it exits")
    args = parser.parse_args()
    if args.parent_pid > 0:
        threading.Thread(target=_watch_parent, args=(args.parent_pid,), daemon=True).start()

    # Load configuration
    config = {
        "BrokerID": "9999",
        "UserID": "",
        "Password": "",
        "AppID": "simnow_client_test",
        "AuthCode": "0000000000000000",
        "TdFront": "tcp://182.254.243.31:30001",
        "MdFront": "tcp://182.254.243.31:30011",
    }
    config_path = args.config or os.path.join(os.path.dirname(os.path.abspath(__file__)), "simnow_config.json")
    if config_path:
        if not os.path.isfile(config_path):
            raise RuntimeError("Configured account credentials file does not exist")
        try:
            with open(config_path, "r", encoding="utf-8") as f:
                loaded = json.load(f)
                config.update(loaded)
                logger.info("Loaded server account configuration")
        except Exception as e:
            raise RuntimeError("Failed to load configured account credentials") from e
        required = ("BrokerID", "UserID", "Password", "AppID", "AuthCode", "TdFront")
        if not all(loaded.get(key) for key in required):
            raise RuntimeError("Configured account credentials are incomplete")

    # Create CTP Trader API
    global g_trader_mgr, g_md_mgr
    logger.info(f"Connecting to CTP Trader Front: {config['TdFront']} ...")
    flow_dir = os.path.abspath(args.flow_dir) if args.flow_dir else os.path.join(os.path.dirname(os.path.abspath(__file__)), "flow_ctp")
    os.makedirs(flow_dir, exist_ok=True)

    trader_api = tdapi.CThostFtdcTraderApi.CreateFtdcTraderApi(flow_dir + os.sep)
    if args.flow_dir:
        config["OrderJournalPath"] = os.path.join(flow_dir, "order_requests.json")
        config["InstrumentMetadataPath"] = os.path.join(flow_dir, "instrument_metadata.json")
    else:
        config.setdefault("OrderJournalPath", os.path.join(flow_dir, "order_requests.json"))
        config.setdefault("InstrumentMetadataPath", os.path.join(flow_dir, "instrument_metadata.json"))
    g_trader_mgr = CtpTraderManager(config)
    g_trader_mgr.api = trader_api
    trader_api.RegisterSpi(g_trader_mgr)
    trader_api.RegisterFront(config["TdFront"])
    trader_api.SubscribePublicTopic(tdapi.THOST_TERT_QUICK)
    trader_api.SubscribePrivateTopic(tdapi.THOST_TERT_RESUME)
    trader_api.Init()

    # Create CTP Market Data API
    md_api = None
    md_front = config.get("MdFront")
    if md_front and mdapi:
        logger.info(f"Connecting to CTP Market Data Front: {md_front} ...")
        md_flow_dir = os.path.join(flow_dir, "md")
        os.makedirs(md_flow_dir, exist_ok=True)
        md_api = mdapi.CThostFtdcMdApi.CreateFtdcMdApi(md_flow_dir + os.sep)
        g_md_mgr = CtpMdManager(config)
        g_md_mgr.api = md_api
        g_md_mgr.instruments_meta = g_trader_mgr.instruments_meta
        md_api.RegisterSpi(g_md_mgr)
        md_api.RegisterFront(md_front)
        md_api.Init()
    elif not mdapi:
        logger.warning("openctp_ctp.thostmduserapi is not available; CTP market data disabled")

    if g_md_mgr:
        threading.Thread(
            target=_sub_churn_reporter, name="ctp-sub-churn", daemon=True
        ).start()

    # Start HTTP Server
    socketserver.ThreadingTCPServer.allow_reuse_address = True
    server_address = ("127.0.0.1", args.port)
    httpd = socketserver.ThreadingTCPServer(server_address, CtpHttpHandler)
    httpd.daemon_threads = True
    logger.info(f"🚀 SimNow CTP Bridge HTTP Service running at http://127.0.0.1:{args.port}")

    try:
        httpd.serve_forever()
    except KeyboardInterrupt:
        logger.info("Stopping CTP Bridge...")
    finally:
        if g_md_mgr:
            g_md_mgr.stop()
        if md_api:
            md_api.Release()
        if g_trader_mgr:
            g_trader_mgr.stop()
        if trader_api:
            trader_api.Release()
        httpd.server_close()


if __name__ == "__main__":
    main()
