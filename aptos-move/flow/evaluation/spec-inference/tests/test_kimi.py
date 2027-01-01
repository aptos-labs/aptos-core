# Copyright © Aptos Foundation
# SPDX-License-Identifier: Apache-2.0
import http.client
import json
import os
from pathlib import Path
import socket
import tempfile
import unittest
from unittest.mock import patch, Mock

from harness import kimi
from harness.artifacts import JsonlWriter, write_json
from harness.config import ExperimentConfig
from harness.credentials import require_provider_auth
from harness.mine import analyze_round, render_markdown
from harness.model_profile import select_model
from harness.sdk_metrics import write_sdk_metrics


class KimiTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)

    def test_pins_and_no_fallback(self):
        output = self.root / "config.json"
        select_model(Path("config/default.json"), output, "kimi")
        cfg = ExperimentConfig.load(output)
        self.assertEqual((cfg.model, cfg.provider_base_url), kimi.PROFILE)
        self.assertEqual((cfg.claude_code_version, cfg.claude_agent_sdk_version, cfg.effort),
                         ("2.1.358", "0.2.139", "high"))
        with patch.dict(os.environ, {"MOVE_INFERENCE_KIMI": "1"}, clear=True):
            require_provider_auth(*kimi.PROFILE)
            with self.assertRaises(ValueError):
                require_provider_auth(kimi.MODEL, "https://example.invalid")
            os.environ["CLAUDE_CODE_OAUTH_TOKEN"] = "wrong"
            with self.assertRaises(ValueError):
                require_provider_auth(*kimi.PROFILE)

    def test_broker_limits_requests_and_rejects_wrong_model(self):
        with patch.object(kimi, "token", return_value="fake-token"), patch.object(
            http.client, "HTTPSConnection"
        ) as https, kimi.broker(limit=1) as (path, server):
            response = https.return_value.getresponse.return_value
            response.status = 200
            response.getheader.return_value = "application/json"
            response.read.return_value = json.dumps({
                "type": "message", "id": "a", "model": kimi.MODEL}).encode()
            for model, status in [("other", 403), (kimi.MODEL, 200), (kimi.MODEL, 429)]:
                client = http.client.HTTPConnection("local")
                client.sock = socket.socket(socket.AF_UNIX)
                client.sock.connect(str(path))
                client.request("POST", "/v1/messages", json.dumps({"model": model}))
                reply = client.getresponse()
                self.assertEqual(reply.status, status)
                self.assertNotIn(b"fake-token", reply.read())
                client.close()
            self.assertEqual(server.requests, 1)
            self.assertEqual(server.response_ids, ["a"])
            self.assertTrue(server.wrong_model)
            https.assert_called_once_with("ai-gateway.aptoslabs.com", timeout=290)
            self.assertEqual(https.return_value.request.call_args.args[3]["x-api-key"], "fake-token")

    def cell(self, name, *, count=1, output=3, first_model=kimi.MODEL, background=False, warmup=False, malformed=False, duplicate=False,
             zero=False, effort="high", started=2, missing=False, truncated=False,
             assistant_error=False, overlap=False, wire_error=False, two=False):
        root = self.root / name
        root.mkdir()
        write_json(root / "run.json", {"config": {"model": kimi.MODEL}, "run_id": name,
                                       "arm": "agent_only", "task_id": "t"})
        write_json(root / "judge.json", {"operational_success": True})
        (root / "controller-events.jsonl").touch()
        usage = dict(input_tokens=2, cache_read_input_tokens=9, cache_creation_input_tokens=0,
                     output_tokens=3, output_tokens_details={"thinking_tokens": 1})
        if zero:
            usage.update(input_tokens=528, cache_read_input_tokens=1280, output_tokens=73)
            output = 73
        assistant = dict.fromkeys(kimi.TOKEN_FIELDS, 0) if zero else dict(usage)
        if assistant_error:
            assistant["output_tokens"] = 1
        events = root / "claude-events.jsonl"
        with JsonlWriter(events) as log:
            log.emit("sdk_query_start", received_monotonic_ns=1)
            for model in (first_model, kimi.MODEL):
                log.emit("sdk_message", received_monotonic_ns=2, message={
                    "type": "assistant", "session_id": "s",
                    "message": {"model": model, "id": "a", "usage": assistant}})
            log.emit("sdk_message", received_monotonic_ns=3, message={
                "type": "result", "session_id": "s", "usage": dict(usage, output_tokens=output),
                "modelUsage": {kimi.MODEL: {}, **({"other": {}} if background else {})},
                "total_cost_usd": 88.0})
        if duplicate or two:
            second = []
            for line in events.read_text().splitlines():
                event = json.loads(line)
                event["received_monotonic_ns"] += 5
                if "message" in event:
                    event["message"]["session_id"] = "s2"
                    if two and event["message"]["type"] == "assistant":
                        event["message"]["message"]["id"] = "b"
                second.append(json.dumps(event))
            with events.open("a") as stream:
                stream.write("\n".join(second) + "\n")
        write_sdk_metrics(events, root / "sdk-metrics.json")
        wire = {key: usage[key] for key in kimi.TOKEN_FIELDS}
        if wire_error:
            wire["input_tokens"] += 1
        if missing:
            del wire["cache_creation_input_tokens"]
        attempts = [{"id": "a", "started_monotonic_ns": started, "http_status": 200,
                     "model": kimi.MODEL, "wire_usage": wire, "wire_complete": not truncated}]
        if overlap:
            path = root / "sdk-metrics.json"
            metrics = json.loads(path.read_text())
            metrics["query_receipt_timings"] *= 2
            write_json(path, metrics)
        if duplicate or two:
            attempts.append(dict(attempts[0], started_monotonic_ns=7, id="b" if two else "a"))
            count += 1
        if malformed:
            attempts.append({"http_status": 200, "started_monotonic_ns": 0})
            count += 1
        if warmup:
            attempts.insert(0, dict(attempts[0], id="startup", started_monotonic_ns=0))
        kimi.audit_cell(root, Mock(requests=count + int(warmup), wrong_model=False,
                                  response_ids=[a["id"] for a in attempts if "id" in a],
                                  attempts=attempts, efforts=[effort] * len(attempts)))
        return json.loads((root / "sdk-metrics.json").read_text())

    def test_authorized_repeat_counts(self):
        metrics = self.cell("repeat", zero=True)
        self.assertTrue(metrics["totals_complete"])
        self.assertEqual(metrics["wire_usage_totals"], metrics["result_usage_totals"])
        self.assertEqual(metrics["wire_usage_totals"]["output_tokens"], 73)
        self.assertFalse(any(metrics["request_usage_totals"].values()))
        self.assertEqual(metrics["task_requests"][0]["query_index"], 0)
        two = self.cell("two", zero=True, two=True)
        self.assertTrue(two["totals_complete"])
        self.assertEqual([a["query_index"] for a in two["task_requests"]], [0, 1])

    def test_wire_gates_and_unavailable_report(self):
        for name, kwargs in [
            ("gap", {"started": 4}), ("overlap", {"overlap": True}),
            ("missing", {"missing": True}), ("truncated", {"truncated": True}),
            ("wrong_effort", {"effort": "max"}), ("no_effort", {"effort": None}),
            ("assistant", {"assistant_error": True}), ("wire", {"wire_error": True}),
        ]:
            with self.subTest(name=name):
                metrics = self.cell(name, zero=True, **kwargs)
                self.assertFalse(metrics["totals_complete"])
                if name in ("gap", "overlap"):
                    self.assertIsNone(metrics["task_requests"][0]["query_index"])
        report = analyze_round(self.root)
        self.assertIsNone(report["by_arm"]["agent_only"]["output_tokens"]["total"])
        self.assertIn("0/8", render_markdown(report))
        self.assertIn("unavailable | unavailable", render_markdown(report))

    def test_ambiguous_and_hidden_requests(self):
        self.assertFalse(self.cell("hidden", malformed=True)["identity_valid"])
        self.assertFalse(self.cell("duplicate", duplicate=True)["totals_complete"])

    def test_interruption_without_judge_or_sdk(self):
        server = Mock(attempts=[{"http_status": 200}], wrong_model=False, efforts=["max"])
        kimi.archive_interruption(self.root, server)
        evidence = json.loads((self.root / "gateway-interruption.json").read_text())
        self.assertFalse(evidence["gateway_identities_verified"])
        self.assertEqual(evidence["forwarded_efforts"], ["max"])
        server.attempts = [{}]
        self.assertTrue(kimi.identities_verified(server))

    def test_wire_usage_keeps_final_delta_and_no_content(self):
        request = {}
        with kimi.broker() as (_, server):
            kimi.observe_response(server, json.dumps({"type": "message_start", "message": {
                "model": kimi.MODEL, "id": "a", "usage": {"input_tokens": 1808, "output_tokens": 0}
            }}), request)
            no_delta = dict(request)
            kimi.observe_response(server, b'{"type":"message_stop"}', no_delta)
            self.assertFalse(no_delta["wire_complete"])
            kimi.observe_response(server, b'{"type":"message_delta","usage":{"output_tokens":55,"text":"private"}}', request)
            self.assertFalse(request.get("wire_complete"))
            kimi.observe_response(server, b'{"type":"message_stop"}', request)
            self.assertTrue(request["wire_complete"])
        self.assertEqual(request["wire_usage"], {"input_tokens": 1808, "output_tokens": 55})

    def test_checks_streamed_identity(self):
        with kimi.broker() as (_, server):
            kimi.observe_response(server, b'{"type":"message_start","message":{"id":"b","model":"other"}}')
            self.assertTrue(server.wrong_model)
            self.assertEqual(server.response_ids, ["b"])

    def test_excludes_pre_query_requests_only(self):
        metrics = self.cell("startup", warmup=True)
        self.assertTrue(metrics["totals_complete"])
        self.assertEqual(metrics["startup_warmups"][0]["id"], "startup")
        self.assertEqual(len(metrics["task_requests"]), 1)

    def test_gated_totals(self):
        good = self.cell("good")
        self.assertEqual(good["request_usage_totals"], good["result_usage_totals"])
        self.assertEqual(good["thinking_tokens"], 1)
        self.assertEqual(good["sdk_cost_raw"], 88)
        self.assertNotIn("sdk_estimated_cost_usd", good)
        self.assertFalse(self.cell("retry", count=2)["totals_complete"])
        self.assertFalse(self.cell("mismatch", output=4)["totals_complete"])
        self.assertFalse(self.cell("fallback", first_model="other")["identity_valid"])
        self.assertFalse(self.cell("background", background=True)["identity_valid"])
        group = analyze_round(self.root)["by_arm"]["agent_only"]
        self.assertEqual(group["runs"], 3)
        self.assertEqual(group["invalid_identity_runs"], 2)
        self.assertEqual(group["usage_complete_runs"], 1)
        self.assertEqual(group["output_tokens"]["total"], 3)
        self.assertIsNone(group["cost_usd"])
