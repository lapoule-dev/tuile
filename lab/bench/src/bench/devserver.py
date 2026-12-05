# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
"""A development server for a store directory, answering the two read requests of §3.2.

Test support and notebook support only: it lets the HTTP reader be tested against the same answers as the worker's."""

from __future__ import annotations

import json
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, unquote, urlparse

from .store import LocalBackend


def serve(directory: str | Path, required_header: tuple[str, str] | None = None) -> tuple[ThreadingHTTPServer, str]:
    """Start the server on a free local port in a thread; return it (call `shutdown`) and its root URL.

    With `required_header`, a request without that header value is answered 401."""
    backend = LocalBackend(directory)

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, format: str, *args: object) -> None:
            pass

        def _send(self, code: int, body: bytes, kind: str = "application/octet-stream", extra: dict[str, str] | None = None) -> None:
            self.send_response(code)
            self.send_header("Content-Type", kind)
            self.send_header("Content-Length", str(len(body)))
            for k, v in (extra or {}).items():
                self.send_header(k, v)
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self) -> None:
            if required_header and self.headers.get(required_header[0]) != required_header[1]:
                return self._send(401, b"")
            url = urlparse(self.path)
            if url.path == "/_list":
                prefix = parse_qs(url.query).get("prefix", [""])[0]
                li = backend.list(prefix)
                body = {"prefix": li.prefix, "prefixes": list(li.prefixes),
                        "objects": [{"key": k, "size": s} for k, s in li.objects]}
                return self._send(200, json.dumps(body).encode(), "application/json")
            key = unquote(url.path.lstrip("/"))
            try:
                data = backend.get(key)
            except (OSError, ValueError):
                return self._send(404, b"")
            rng = self.headers.get("Range")
            if rng and rng.startswith("bytes="):
                a, _, b = rng[6:].partition("-")
                lo, hi = int(a), min(int(b), len(data) - 1)
                return self._send(206, data[lo : hi + 1], extra={"Content-Range": f"bytes {lo}-{hi}/{len(data)}"})
            self._send(200, data)

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server, f"http://127.0.0.1:{server.server_address[1]}"
