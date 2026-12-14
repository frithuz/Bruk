#!/usr/bin/env python3
"""Print the standalone relay's rows from a local disposable profile."""

import argparse
import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


class Receiver(BaseHTTPRequestHandler):
    def setup(self):
        super().setup()
        self.connection.settimeout(5)

    def log_message(self, *_):
        # Request headers and paths are never diagnostics.
        pass

    def do_POST(self):
        try:
            size = int(self.headers.get("Content-Length", "0"))
            if self.path != "/records" or not 0 < size <= 256 * 1024:
                raise ValueError
            batch = json.loads(self.rfile.read(size))
            rows = batch["rows"]
            if not isinstance(rows, list) or not 1 <= len(rows) <= 64:
                raise ValueError
            allowed = {"trace", "span", "parent", "operation", "outcome",
                       "measure", "unit", "amount", "kind"}
            if any(not isinstance(row, dict) or row.keys() - allowed for row in rows):
                raise ValueError
        except (ValueError, KeyError, TypeError, TimeoutError, RecursionError):
            self.send_error(400)
            return
        print(json.dumps(rows), flush=True)
        self.send_response(204)
        self.end_headers()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port", type=int, default=4319)
    args = parser.parse_args()
    with ThreadingHTTPServer(("127.0.0.1", args.port), Receiver) as server:
        print(f"Listening at http://127.0.0.1:{server.server_port}/records", flush=True)
        try:
            server.serve_forever()
        except KeyboardInterrupt:
            pass
