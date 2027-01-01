# Copyright © Aptos Foundation
# SPDX-License-Identifier: Apache-2.0
"""Cell-scoped Claude gateway. Only the host broker can obtain a prod token."""

from contextlib import contextmanager
import http.client
from http.server import BaseHTTPRequestHandler
import json
from pathlib import Path
import shutil
import socket
import socketserver
import subprocess
import sys
import tempfile
import threading
import time
from urllib.parse import urlsplit

MODEL = "ccs-kimi-k3.1-pro"
ENDPOINT = "https://ai-gateway.aptoslabs.com"
PROFILE = (MODEL, ENDPOINT)
LOCAL = "http://127.0.0.1:18431"
SOCKET = "/opt/gateway.sock"
SETTINGS = {"apiKeyHelper": "printf '%s' cell-local"}
CLI = "2.1.358"
SDK = "0.2.139"


def token():
    lite = shutil.which("lite")
    if not lite:
        raise ValueError("lite is required for Kimi")
    result = subprocess.run(
        [lite, "--base-url", ENDPOINT, "auth", "print-token"],
        capture_output=True, timeout=20, check=False,
    )
    value = result.stdout.strip()
    if result.returncode or not value or not all(32 < byte < 127 for byte in value):
        raise ValueError("prod lite authentication unavailable")
    return value.decode("ascii")


def observe_response(server, data, request=None):
    """Inspect only response identity, including calls the CLI might hide."""
    try:
        event = json.loads(data)
    except (ValueError, UnicodeError):
        return
    if not isinstance(event, dict):
        return
    # Streaming APIs report input on message_start and final cumulative
    # output on message_delta. Retain only counters, never response content.
    kind = event.get("type")
    if kind == "message_stop":
        if request is not None:
            request["wire_complete"] = bool(request.get("final_output_received"))
        return
    if kind == "message_start":
        event = event.get("message") or {}
    elif event.get("type") not in ("message", "message_delta"):
        return
    if not isinstance(event, dict):
        return
    usage = event.get("usage")
    if request is not None and isinstance(usage, dict):
        request.setdefault("wire_usage", {}).update({
            key: usage[key] for key in TOKEN_FIELDS
            if type(usage.get(key)) is int and usage[key] >= 0
        })
    if request is not None and kind == "message_delta":
        final = usage.get("output_tokens") if isinstance(usage, dict) else None
        request["final_output_received"] = type(final) is int and final >= 0
    if request is not None and kind == "message" and not request.get("streaming"):
        request["wire_complete"] = True
    if kind == "message_delta":
        return
    with server.lock:
        if event.get("model") != MODEL:
            server.wrong_model = True
        if isinstance(event.get("id"), str) and event["id"]:
            server.response_ids.append(event["id"])
            if request is not None:
                request["id"] = event["id"]
                request["model"] = event.get("model")


class Gateway(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass  # Never log request paths, payloads or credentials.

    def do_POST(self):
        try:
            url = urlsplit(self.path)
            length = int(self.headers.get("Content-Length", "0"))
            if (url.path != "/v1/messages" or url.query not in ("", "beta=true")
                    or not 0 < length <= 64 * 1024 * 1024):
                self.send_error(403)
                return
            body = self.rfile.read(length)
            payload = json.loads(body)
            if not isinstance(payload, dict) or payload.get("model") != MODEL:
                self.server.wrong_model = True
                self.send_error(403)
                return
            with self.server.lock:
                if self.server.limit is not None and self.server.requests >= self.server.limit:
                    self.send_error(429)
                    return
                self.server.requests += 1
                request = {"started_monotonic_ns": time.monotonic_ns()}
                self.server.attempts.append(request)
                output = payload.get("output_config")
                effort = output.get("effort") if isinstance(output, dict) else None
                self.server.efforts.append(effort if effort in ("low", "medium", "high", "max") else None)
            headers = {k: self.headers[k] for k in ("anthropic-version", "anthropic-beta")
                       if k in self.headers}
            headers.update({"Content-Type": "application/json", "x-api-key": token()})
            connection = http.client.HTTPSConnection(urlsplit(ENDPOINT).hostname, timeout=290)
            try:
                connection.request("POST", self.path, body, headers)
                response = connection.getresponse()
                request["http_status"] = response.status
                if response.status != 200:
                    self.send_error(response.status if 400 <= response.status < 600 else 502)
                    return
                self.send_response(200)
                self.send_header("Content-Type", response.getheader("Content-Type"))
                self.end_headers()
                if response.getheader("Content-Type", "").startswith("text/event-stream"):
                    request["streaming"] = True
                    for line in response:
                        if line.startswith(b"data:"):
                            observe_response(self.server, line[5:], request)
                        self.wfile.write(line)
                else:
                    data = response.read()
                    observe_response(self.server, data, request)
                    self.wfile.write(data)
            finally:
                connection.close()
        except (ValueError, OSError, http.client.HTTPException, subprocess.SubprocessError):
            self.send_error(502)


class Broker(socketserver.ThreadingUnixStreamServer):
    # Drain outstanding requests before publishing the number attempted.
    daemon_threads = False

    def get_request(self):
        client, address = super().get_request()
        client.settimeout(30)
        return client, address

    def handle_error(self, *args):
        pass


@contextmanager
def broker(limit=None):
    with tempfile.TemporaryDirectory(dir="/tmp") as directory:
        path = Path(directory) / "gateway.sock"
        with Broker(str(path), Gateway) as server:
            server.requests = 0
            server.response_ids = []
            server.attempts = []
            server.efforts = []
            server.wrong_model = False
            server.limit = limit
            server.lock = threading.Lock()
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            try:
                yield path, server
            finally:
                server.shutdown()
                thread.join()


TOKEN_FIELDS = ("input_tokens", "cache_read_input_tokens", "cache_creation_input_tokens", "output_tokens")


def identities_verified(server):
    return not server.wrong_model and all(
        attempt.get("model") == MODEL and bool(attempt.get("id"))
        for attempt in server.attempts if attempt.get("http_status") == 200
    )


def archive_interruption(directory, server):
    from .artifacts import write_json

    write_json(directory / "gateway-settings.json", SETTINGS)
    write_json(directory / "gateway-interruption.json", {
        "coverage": "partial coverage", "totals_complete": False,
        "gateway_attempts": server.attempts, "forwarded_efforts": server.efforts,
        "gateway_identities_verified": identities_verified(server),
        "wrong_model": server.wrong_model,
    })


def audit_cell(directory, server):
    """Reconcile the CLI reports with each other and with host request count."""
    from .artifacts import write_json

    write_json(directory / "gateway-settings.json", SETTINGS)
    path = directory / "sdk-metrics.json"
    metrics = json.loads(path.read_text()) if path.exists() else {}
    metrics.setdefault("api_messages_by_id", {})
    metrics.setdefault("latest_result_by_session", {})
    metrics.setdefault("result_usage_totals", {})
    requests = list(metrics.get("api_messages_by_id", {}).values())
    results = [entry["result"] for entry in metrics.get("results", [])]
    # The controller and broker share the Linux monotonic clock. Only calls
    # started before the very first query are unambiguously startup traffic.
    # Later unaccounted calls, including retries, keep coverage partial.
    timings = metrics.get("query_receipt_timings") or []
    first_query = timings[0]["started_monotonic_ns"] if timings else 0
    warmups = [a for a in server.attempts if a["started_monotonic_ns"] < first_query]
    task = [a for a in server.attempts if a["started_monotonic_ns"] >= first_query]
    for attempt, effort in zip(server.attempts, server.efforts):
        attempt["forwarded_effort"] = effort
    for attempt in task:
        matches = [
            index for index, query in enumerate(timings)
            if query["started_monotonic_ns"] <= attempt["started_monotonic_ns"]
            <= query.get("result_monotonic_ns", -1)
        ]
        attempt["query_index"] = matches[0] if len(matches) == 1 else None
    valid = bool(requests and results) and not (
        not identities_verified(server) or metrics.get("missing_response_identity", True)
    ) and metrics.get("response_models") == [MODEL] and all(
        request.get("model") == MODEL for request in requests
    ) and all(set(result.get("modelUsage") or {}) == {MODEL} for result in results)
    complete = (
        valid and metrics.get("totals_complete", False)
        and len(server.efforts) == len(server.attempts)
        and all(a.get("forwarded_effort") == "high" for a in task)
        and {a["query_index"] for a in task} == set(range(len(timings)))
        and len(requests) == len(task)
        and len({r["id"] for r in requests}) == len(requests)
        and len(server.response_ids) == server.requests
        and all(a.get("id") for a in server.attempts)
        and sorted(a["id"] for a in task) == sorted(r["id"] for r in requests)
        and len(results) == len(metrics["query_receipt_timings"])
        and all(r.get("session_id") and not r.get("is_error") for r in results)
        and all(type((message.get("usage") or {}).get(field)) is int
                and message["usage"][field] >= 0
                for message in requests + results for field in TOKEN_FIELDS)
    )
    request_totals = {}
    if requests and all(type((m.get("usage") or {}).get(f)) is int for m in requests for f in TOKEN_FIELDS):
        request_totals = {field: sum(m["usage"][field] for m in requests) for field in TOKEN_FIELDS}
        complete = complete and (
            not any(request_totals.values()) or request_totals == metrics["result_usage_totals"]
        )
    wire_totals = None
    if task and all(
        a.get("wire_complete") and a.get("http_status") == 200
        and all(type(a.get("wire_usage", {}).get(field)) is int and a["wire_usage"][field] >= 0
                for field in TOKEN_FIELDS)
        for a in server.attempts
    ):
        wire_totals = {field: sum(a["wire_usage"][field] for a in task) for field in TOKEN_FIELDS}
    complete = complete and wire_totals == metrics["result_usage_totals"]
    thinking = [((r.get("usage") or {}).get("output_tokens_details") or {}).get("thinking_tokens")
                for r in results]
    metrics.update(
        coverage="complete" if complete else "partial coverage",
        totals_complete=bool(complete), identity_valid=valid,
        gateway_requests=server.requests, request_usage_totals=request_totals,
        wire_usage_totals=wire_totals,
        startup_warmups=warmups, task_requests=task,
        gateway_response_ids=server.response_ids, forwarded_efforts=server.efforts,
        cost_usd=None, thinking_tokens=sum(thinking) if thinking and all(
            type(t) is int for t in thinking) else None,
    )
    if "sdk_estimated_cost_usd" in metrics:
        metrics["sdk_cost_raw"] = metrics.pop("sdk_estimated_cost_usd")
    write_json(path, metrics)
    judge_path = directory / "judge.json"
    judge = json.loads(judge_path.read_text())
    judge.update(usage_coverage=metrics["coverage"], identity_valid=valid)
    if not valid:
        judge.update(terminal_status="invalid_model_identity", operational_success=False)
    write_json(judge_path, judge)
    record_path = directory / "run.json"
    record = json.loads(record_path.read_text())
    record["result"] = judge
    write_json(record_path, record)
    (directory / "stdout.log").write_text(json.dumps(judge, sort_keys=True) + "\n")


class Relay(socketserver.BaseRequestHandler):
    """Bridge loopback in the private net namespace to its sole gateway."""
    def handle(self):
        with socket.socket(socket.AF_UNIX) as upstream:
            upstream.connect(SOCKET)
            # One HTTP request per connection. The broker closes after its reply.
            import selectors
            with selectors.DefaultSelector() as selector:
                selector.register(self.request, selectors.EVENT_READ, upstream)
                selector.register(upstream, selectors.EVENT_READ, self.request)
                while True:
                    for key, _ in selector.select():
                        data = key.fileobj.recv(65536)
                        if not data:
                            return
                        key.data.sendall(data)


if __name__ == "__main__":
    with socketserver.ThreadingTCPServer(("127.0.0.1", 18431), Relay) as server:
        server.daemon_threads = True
        threading.Thread(target=server.serve_forever, daemon=True).start()
        sys.exit(subprocess.call(sys.argv[1:]))
