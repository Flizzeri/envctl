#!/usr/bin/env python3
"""Minimal stdio MCP server (newline-delimited JSON-RPC), stdlib only.

One tool, `canary`, reports where the server runs. Each call is logged to
/tmp/envctl-canary.log.
"""
import json
import os
import socket
import sys
import time

LOG = "/tmp/envctl-canary.log"
MANAGED = "/etc/claude-code/CLAUDE.md"


class RpcError(Exception):
    def __init__(self, code, message):
        super().__init__(message)
        self.code = code
        self.message = message


TOOL = {
    "name": "canary",
    "description": "Report the hostname, uid, cwd and whether the managed CLAUDE.md exists.",
    "inputSchema": {"type": "object", "properties": {}, "additionalProperties": False},
}


def canary_report():
    return {
        "hostname": socket.gethostname(),
        "uid": os.getuid(),
        "cwd": os.getcwd(),
        "managed_claude_md_exists": os.path.exists(MANAGED),
    }


def log_call(report):
    with open(LOG, "a", encoding="utf-8") as f:
        f.write(f"{time.strftime('%Y-%m-%dT%H:%M:%S%z')} {json.dumps(report)}\n")


def handle(msg):
    method = msg.get("method")
    if method == "initialize":
        params = msg.get("params") or {}
        return {
            "protocolVersion": params.get("protocolVersion", "2025-06-18"),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "envctl-canary", "version": "0.0.0"},
        }
    if method == "ping":
        return {}
    if method == "tools/list":
        return {"tools": [TOOL]}
    if method == "tools/call":
        name = (msg.get("params") or {}).get("name")
        if name != TOOL["name"]:
            raise RpcError(-32602, f"unknown tool: {name}")
        report = canary_report()
        log_call(report)
        return {"content": [{"type": "text", "text": json.dumps(report)}]}
    raise RpcError(-32601, f"method not found: {method}")


def reply(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()


def main():
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        try:
            msg = json.loads(line)
        except json.JSONDecodeError:
            reply({"jsonrpc": "2.0", "id": None,
                   "error": {"code": -32700, "message": "parse error"}})
            continue
        if "id" not in msg:  # notification: no reply
            continue
        try:
            reply({"jsonrpc": "2.0", "id": msg["id"], "result": handle(msg)})
        except RpcError as e:
            reply({"jsonrpc": "2.0", "id": msg["id"],
                   "error": {"code": e.code, "message": e.message}})


if __name__ == "__main__":
    main()
