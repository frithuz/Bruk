#!/usr/bin/env python3
"""Receive synthetic versions on loopback. All copies disappear at exit."""

import argparse
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import re
from threading import Lock
import uuid

MAX_BYTES = 8 * 1024 * 1024
CHUNK = 64 * 1024


class Archive:
    def __init__(self):
        self.staged = {}
        self.committed = {}

    def accept(self, method, path, data):
        match = re.fullmatch(r"/archive/([a-f0-9-]{36})(?:/(\d{1,8}))?", path)
        if not match:
            raise ValueError()
        delivery, offset = match.groups()
        if str(uuid.UUID(delivery)) != delivery:
            raise ValueError()
        if delivery not in self.staged and len(self.staged) >= 16:
            return 403, b""
        staged = self.staged.setdefault(delivery, bytearray())
        if method == "PUT" and offset is not None and 0 < len(data) <= CHUNK:
            start = int(offset)
            end = start + len(data)
            if start == len(staged) and end <= MAX_BYTES and delivery not in self.committed:
                staged.extend(data)
            elif staged[start:end] != data:
                return 409, b""
            return 204, b""
        if method != "POST" or offset is not None:
            raise ValueError()
        record = json.loads(data)
        artifact = record["artifact"]
        if (set(record) != {"version", "contents", "artifact"} or record["version"] != 1
                or type(record["contents"]) is not bool
                or str(uuid.UUID(artifact["version_id"])) != artifact["version_id"]
                or not re.fullmatch("[a-f0-9]{64}", artifact["sha256"])
                or not 0 <= artifact["byte_count"] <= MAX_BYTES):
            raise ValueError()
        if record["contents"]:
            if len(staged) != artifact["byte_count"] or hashlib.sha256(staged).hexdigest() != artifact["sha256"]:
                return 409, b""
        elif staged:
            return 409, b""
        if self.committed.setdefault(delivery, record) != record:
            return 409, b""
        return 201, artifact["sha256"].encode()


def server(accept, port=0):
    lock = Lock()

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def process(self):
            try:
                self.connection.settimeout(10)
                size = int(self.headers.get("Content-Length", 0))
                if not 0 <= size <= CHUNK or self.headers.get("Transfer-Encoding"):
                    raise ValueError()
                data = self.rfile.read(size)
                if len(data) != size:
                    raise ValueError()
                with lock:
                    status, body = accept(self.command, self.path, self.headers, data)
            except (ValueError, TypeError, KeyError, AttributeError):
                status, body = 400, b""
            self.send_response(status)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            if body:
                self.wfile.write(body)

        do_PUT = do_POST = do_GET = process

    return ThreadingHTTPServer(("127.0.0.1", port), Handler)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port", type=int, default=4320)
    args = parser.parse_args()
    archive = Archive()

    def accept(method, path, headers, data):
        status, body = archive.accept(method, path, data)
        if status == 201:
            item = archive.committed[path.rsplit("/", 1)[1]]
            print("Verified file" if item["contents"] else "Inventory", item["artifact"]["version_id"],
                  item["artifact"]["byte_count"], body.decode(), flush=True)
        return status, body

    with server(accept, args.port) as http:
        print(f"Listening on 127.0.0.1:{http.server_port}", flush=True)
        try:
            http.serve_forever()
        except KeyboardInterrupt:
            pass


if __name__ == "__main__":
    main()
