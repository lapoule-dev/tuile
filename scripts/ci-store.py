#!/usr/bin/env python3
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
"""Put and get the CI's files in the runner's object store (S3 API).

    ci-store.py check <key>        write a tiny object at <key>, read it back
    ci-store.py put <file> <key>   upload <file> to <key>
    ci-store.py get <key> <file>   download <key> to <file>

<key> is relative to the store's prefix: `put f a/b` writes `<prefix>/a/b`.

The store, setting by setting: each one is read from the first variable of
its line that is set and not empty (an empty variable counts as absent: a
workflow's `env` set from an unset repository variable is an empty string):

    bucket     TUILE_CI_STORE_BUCKET    (required: no fallback)
    region     TUILE_CI_STORE_REGION    SCCACHE_REGION
    endpoint   TUILE_CI_STORE_ENDPOINT  (none: the regional AWS host)
    key id     TUILE_CI_STORE_KEY_ID    AWS_ACCESS_KEY_ID
    secret     TUILE_CI_STORE_SECRET    AWS_SECRET_ACCESS_KEY
    prefix     TUILE_CI_STORE_PREFIX    `test-archive`

and how it is used, each its variable or its default (an invalid value is an
error): TUILE_CI_STORE_PART_BYTES (32 MiB, at least 5 MiB, raised by itself
when a file would need more than 10,000 parts), TUILE_CI_STORE_PARALLEL (4
parts in flight), TUILE_CI_STORE_CONNECT_TIMEOUT (10 s per address, TCP and
TLS) and TUILE_CI_STORE_IO_TIMEOUT (120 s per read or write).

The workflows name none of these: they are the runner's, from its
environment, so that a pull request from a fork, which is given no repository
variable and no secret, finds the store like any other run.

The bucket is the archives' own, never the compile cache's. The credentials
and the region may be the compile cache's (SCCACHE_REGION, AWS_*, as
`.github/actions/linux-host` exports them); the endpoint never is, since
another bucket may live elsewhere. Without an endpoint the bucket's regional
AWS host is used (virtual-hosted style; path style when the bucket name has
a dot, which TLS cannot match); with one, path-style addressing on it. HTTPS
only.

Requests are signed with AWS Signature Version 4 (service `s3`) over an
`UNSIGNED-PAYLOAD`: the file is streamed with its Content-Length, never read
whole. A file larger than one part is a multipart upload: its parts go up
in parallel, each streamed from the file at its offset, each with its own
attempts, so a part that fails is sent again alone. Every request has its
own bounded attempts on connection errors and 5xx; a failure names the phase
it happened in (resolving, connecting, TLS handshake, sending, waiting for
the answer, reading the answer). `get` that loses the connection continues
from the bytes it has, with a Range request. Nothing here prints a credential, a signature or a request header,
even on an error: a failure prints the HTTP status and the store's error code
and message, and any text that would contain a credential is redacted.

Python standard library only.
"""

import concurrent.futures
import hashlib
import hmac
import http.client
import os
import re
import socket
import ssl
import sys
import tempfile
import threading
import time
import urllib.parse
from xml.sax.saxutils import escape as xml_escape
from xml.sax.saxutils import unescape as xml_unescape

ALGORITHM = "AWS4-HMAC-SHA256"
SERVICE = "s3"
UNSIGNED_PAYLOAD = "UNSIGNED-PAYLOAD"
DEFAULT_PREFIX = "test-archive"
# The region signed for when an endpoint is given without one: what
# S3-compatible stores accept by default.
DEFAULT_ENDPOINT_REGION = "us-east-1"
MIB = 1024 * 1024
CHUNK = MIB
# A file larger than one part goes up in parts (multipart upload). The S3
# API's bounds: a part of at least 5 MiB (but the last) and at most 5 GiB,
# at most 10,000 parts.
DEFAULT_PART_BYTES = 32 * MIB
MIN_PART_BYTES = 5 * MIB
MAX_PART_BYTES = 5 * 1024 * MIB
MAX_PARTS = 10_000
DEFAULT_PARALLEL = 4
MAX_PARALLEL = 64
# Each request has its own attempts; a pause of 1, 2, 4, 8 s between them.
ATTEMPTS = 5
# `check` must say in about a minute that the path to the store is dead:
# three attempts, and a short wait for an answer (its objects are tiny).
CHECK_ATTEMPTS = 3
CHECK_IO_TIMEOUT = 15.0
# Connecting (TCP, then TLS) to one address, and then any one read or write.
DEFAULT_CONNECT_TIMEOUT = 10.0
DEFAULT_IO_TIMEOUT = 120.0
# The most of an error body that is read, to find its code and message.
MAX_ERROR_BODY = 64 * 1024

# (setting, its own variable, the compile cache's variable or None)
SETTINGS = (
    ("bucket", "TUILE_CI_STORE_BUCKET", None),
    ("region", "TUILE_CI_STORE_REGION", "SCCACHE_REGION"),
    ("endpoint", "TUILE_CI_STORE_ENDPOINT", None),
    ("key_id", "TUILE_CI_STORE_KEY_ID", "AWS_ACCESS_KEY_ID"),
    ("secret", "TUILE_CI_STORE_SECRET", "AWS_SECRET_ACCESS_KEY"),
    ("prefix", "TUILE_CI_STORE_PREFIX", None),
)


class StoreError(Exception):
    """A failure whose text is safe to print."""


# --- Signature Version 4 ---------------------------------------------------


def uri_encode(text, keep_slash):
    """S3's URI encoding: every byte but A-Z a-z 0-9 - . _ ~ is %XX (upper
    case), and `/` too unless it separates the segments of a path."""
    return urllib.parse.quote(text, safe="/" if keep_slash else "", encoding="utf-8")


def canonical_query(params):
    """The canonical query string of (name, value) pairs."""
    encoded = sorted((uri_encode(k, False), uri_encode(v, False)) for k, v in params)
    return "&".join(f"{k}={v}" for k, v in encoded)


def canonical_headers(headers):
    """(canonical header block, signed header list) of a {name: value}."""
    lowered = {}
    for name, value in headers.items():
        lowered[name.strip().lower()] = " ".join(str(value).split())
    names = sorted(lowered)
    block = "".join(f"{n}:{lowered[n]}\n" for n in names)
    return block, ";".join(names)


def canonical_request(method, canonical_uri, query, headers, payload_hash):
    """The canonical request; `canonical_uri` is already encoded, `query` is
    the canonical query string."""
    block, signed = canonical_headers(headers)
    return "\n".join([method, canonical_uri, query, block, signed, payload_hash])


def credential_scope(amz_date, region, service=SERVICE):
    return f"{amz_date[:8]}/{region}/{service}/aws4_request"


def string_to_sign(amz_date, scope, request):
    digest = hashlib.sha256(request.encode("utf-8")).hexdigest()
    return "\n".join([ALGORITHM, amz_date, scope, digest])


def _hmac(key, text):
    return hmac.new(key, text.encode("utf-8"), hashlib.sha256).digest()


def signing_key(secret, date, region, service=SERVICE):
    key = _hmac(("AWS4" + secret).encode("utf-8"), date)
    key = _hmac(key, region)
    key = _hmac(key, service)
    return _hmac(key, "aws4_request")


def signature(secret, amz_date, region, request, service=SERVICE):
    """The hex signature of a canonical request."""
    scope = credential_scope(amz_date, region, service)
    key = signing_key(secret, amz_date[:8], region, service)
    to_sign = string_to_sign(amz_date, scope, request)
    return hmac.new(key, to_sign.encode("utf-8"), hashlib.sha256).hexdigest()


def authorization(key_id, secret, region, amz_date, method, canonical_uri, query, headers,
                  payload_hash, service=SERVICE):
    """The Authorization header's value."""
    request = canonical_request(method, canonical_uri, query, headers, payload_hash)
    _, signed = canonical_headers(headers)
    scope = credential_scope(amz_date, region, service)
    sig = signature(secret, amz_date, region, request, service)
    return f"{ALGORITHM} Credential={key_id}/{scope}, SignedHeaders={signed}, Signature={sig}"


# --- The store -------------------------------------------------------------


class Store:
    """Where the objects go. Its repr never shows a credential."""

    def __init__(self, bucket, region, endpoint, key_id, secret, prefix,
                 part_bytes=DEFAULT_PART_BYTES, parallel=DEFAULT_PARALLEL,
                 connect_timeout=DEFAULT_CONNECT_TIMEOUT, io_timeout=DEFAULT_IO_TIMEOUT):
        self.bucket = bucket
        self.part_bytes = part_bytes
        self.parallel = parallel
        self.connect_timeout = connect_timeout
        self.io_timeout = io_timeout
        self.attempts = ATTEMPTS
        self.endpoint = endpoint
        self.key_id = key_id
        self.secret = secret
        self.prefix = prefix.strip("/")
        if not self.prefix:
            raise StoreError("the store's prefix is empty")
        if endpoint:
            parsed = urllib.parse.urlsplit(endpoint if "://" in endpoint else "https://" + endpoint)
            if parsed.scheme != "https":
                raise StoreError("the store's endpoint must be https")
            if not parsed.hostname or parsed.query or parsed.fragment:
                raise StoreError("the store's endpoint must be https://host[:port][/path]")
            self.host = parsed.netloc
            self.hostname = parsed.hostname
            self.port = parsed.port or 443
            self.base_path = parsed.path.rstrip("/") + "/" + uri_encode(bucket, False)
            self.region = region or DEFAULT_ENDPOINT_REGION
            self.addressing = "path-style"
        else:
            if not region:
                raise StoreError("the store has no region and no endpoint")
            self.region = region
            self.port = 443
            if "." in bucket:
                self.host = f"s3.{region}.amazonaws.com"
                self.base_path = "/" + uri_encode(bucket, False)
                self.addressing = "path-style"
            else:
                self.host = f"{bucket}.s3.{region}.amazonaws.com"
                self.base_path = ""
                self.addressing = "virtual-hosted"
            self.hostname = self.host

    def __repr__(self):
        return f"Store(addressing={self.addressing!r}, prefix={self.prefix!r})"

    def full_key(self, key):
        segments = key.split("/")
        if not key or any(s in ("", ".", "..") for s in segments):
            raise StoreError(f"invalid key {key!r}: empty, absolute or with an empty, . or .. segment")
        return f"{self.prefix}/{key}"

    def path(self, key):
        """The encoded request path (also the canonical URI) of a key."""
        return self.base_path + "/" + uri_encode(self.full_key(key), True)

    def redact(self, text):
        for value in (self.secret, self.key_id):
            if value:
                text = text.replace(value, "***")
        return text


# (setting, variable, parse, lowest, highest, what a value must be)
TUNING = (
    ("part_bytes", "TUILE_CI_STORE_PART_BYTES", int, MIN_PART_BYTES, MAX_PART_BYTES,
     f"a whole number of bytes from {MIN_PART_BYTES} (5 MiB) to {MAX_PART_BYTES} (5 GiB)"),
    ("parallel", "TUILE_CI_STORE_PARALLEL", int, 1, MAX_PARALLEL,
     f"a whole number of parts in flight from 1 to {MAX_PARALLEL}"),
    ("connect_timeout", "TUILE_CI_STORE_CONNECT_TIMEOUT", float, 0.1, 600.0,
     "a number of seconds from 0.1 to 600"),
    ("io_timeout", "TUILE_CI_STORE_IO_TIMEOUT", float, 0.1, 3600.0,
     "a number of seconds from 0.1 to 3600"),
)


def tuning_from_env(env):
    """Part size, parallelism and timeouts: each its variable, else its
    default; a value that is not valid is an error, never ignored."""
    values = {}
    for setting, variable, parse, lowest, highest, must in TUNING:
        text = env.get(variable)
        if not text:
            continue
        try:
            value = parse(text.strip())
        except ValueError:
            value = None
        if value is None or value != value or not lowest <= value <= highest:
            raise StoreError(f"{variable} must be {must}")
        values[setting] = value
    return values


def store_from_env(env):
    """The store, each setting from the first variable of its line that is
    set and not empty (see the module's doc)."""
    values = {}
    names = {}
    for setting, own, fallback in SETTINGS:
        values[setting] = env.get(own) or (env.get(fallback) if fallback else None) or None
        names[setting] = f"{own} or {fallback}" if fallback else own
    values["prefix"] = values["prefix"] or DEFAULT_PREFIX
    values.update(tuning_from_env(env))
    missing = [names[s] for s in ("bucket", "key_id", "secret") if not values[s]]
    if not values["region"] and not values["endpoint"]:
        missing.append(f"{names['region']} (or TUILE_CI_STORE_ENDPOINT)")
    if missing:
        raise StoreError(
            "the runner's object store is not configured; the job must be given "
            + ", ".join(missing))
    return Store(**values)


# --- Requests --------------------------------------------------------------


def _amz_date():
    return time.strftime("%Y%m%dT%H%M%SZ", time.gmtime())


def wire_query(params):
    """The query as sent: the canonical order, and a name without a value
    written alone (`?uploads`)."""
    encoded = sorted((uri_encode(k, False), uri_encode(v, False)) for k, v in params)
    return "&".join(f"{k}={v}" if v else k for k, v in encoded)


def signed_headers(store, method, path, query="", extra=None):
    """The request's headers, signed; `query` is the canonical query."""
    amz_date = _amz_date()
    signed = {
        "host": store.host,
        "x-amz-content-sha256": UNSIGNED_PAYLOAD,
        "x-amz-date": amz_date,
    }
    auth = authorization(store.key_id, store.secret, store.region, amz_date, method, path, query,
                         signed, UNSIGNED_PAYLOAD)
    headers = {"Host": store.host, "x-amz-content-sha256": UNSIGNED_PAYLOAD,
               "x-amz-date": amz_date, "Authorization": auth}
    headers.update(extra or {})
    return headers


def describe(error):
    """The exception's type and, for a system error, its errno text only:
    never the exception's own text, which may quote a request or a host."""
    if isinstance(error, PhaseError):
        return str(error)
    text = type(error).__name__
    if isinstance(error, ssl.SSLError):
        # Its errno text may quote the host name: its short reason only.
        reason = getattr(error, "reason", None)
        return f"{text}: {reason}" if isinstance(reason, str) and reason else text
    strerror = getattr(error, "strerror", None) if isinstance(error, OSError) else None
    return f"{text}: {strerror}" if isinstance(strerror, str) and strerror else text


class PhaseError(Exception):
    """A connection failure, with the phase it happened in. Its text is the
    phase, the addresses tried and the cause's type: safe to print."""

    def __init__(self, phase, cause, tried=None):
        super().__init__(phase)
        self.phase = phase
        self.cause = cause
        self.tried = tried

    def __str__(self):
        where = self.phase
        if self.tried is not None:
            where += f" ({self.tried} address{'es' if self.tried != 1 else ''} tried)"
        return f"{where}: {describe(self.cause)}" if self.cause is not None else where


_CONNECTION_ERRORS = (OSError, http.client.HTTPException)


def _connect(store):
    """An HTTPS connection to the store: every address the name resolves to
    is tried in turn, TCP and TLS each bounded by the connect timeout; the
    reads and writes after it by the I/O timeout."""
    try:
        infos = socket.getaddrinfo(store.hostname, store.port, type=socket.SOCK_STREAM)
    except _CONNECTION_ERRORS as error:
        raise PhaseError("resolving", error) from None
    if not infos:
        raise PhaseError("resolving", None, tried=0)
    context = ssl.create_default_context()
    failure = None
    for family, kind, proto, _, address in infos:
        sock = socket.socket(family, kind, proto)
        phase = "connecting"
        try:
            sock.settimeout(store.connect_timeout)
            sock.connect(address)
            phase = "TLS handshake"
            # The TLS socket takes the descriptor over: from here it is the
            # one to close, the plain socket holds nothing any more.
            sock = context.wrap_socket(sock, server_hostname=store.hostname,
                                       do_handshake_on_connect=False)
            sock.settimeout(store.connect_timeout)
            sock.do_handshake()
        except _CONNECTION_ERRORS as error:
            sock.close()
            failure = (phase, error)
            continue
        sock.settimeout(store.io_timeout)
        conn = http.client.HTTPSConnection(store.host, timeout=store.io_timeout,
                                           context=context, blocksize=CHUNK)
        conn.sock = sock
        return conn
    raise PhaseError(failure[0], failure[1], tried=len(infos))


def _exchange(store, method, path, params=(), body=None, extra=None):
    """Sends one signed request; returns (connection, response)."""
    conn = _connect(store)
    try:
        headers = signed_headers(store, method, path, canonical_query(params), extra)
        query = wire_query(params)
        try:
            conn.request(method, path + ("?" + query if query else ""), body=body,
                         headers=headers)
        except _CONNECTION_ERRORS as error:
            raise PhaseError("sending", error) from None
        try:
            response = conn.getresponse()
        except _CONNECTION_ERRORS as error:
            raise PhaseError("waiting for the answer", error) from None
        return conn, response
    except BaseException:
        conn.close()
        raise


def _read(response, size=None):
    """The answer's body, to `size` bytes or to the length it declares.

    `size` is never -1 here: `http.client` reads a negative size straight
    from the socket, past the length the answer declares, and such a read
    ends only when the store closes the connection — minutes, on a store
    that keeps it alive. `None` reads to the declared length instead, which
    for the empty answer of a write is no read at all.
    """
    try:
        return response.read(size)
    except _CONNECTION_ERRORS as error:
        raise PhaseError("reading the answer", error) from None


def _error_fields(body):
    found = {}
    for tag in ("Code", "Message"):
        match = re.search(rf"<{tag}>(.*?)</{tag}>", body, re.S)
        found[tag] = match.group(1).strip()[:300] if match else ""
    return found


def _error_text(store, response, body=None):
    """`HTTP <status> <code>: <message>`, from the store's XML error body."""
    if body is None:
        body = _read(response, MAX_ERROR_BODY).decode("utf-8", "replace")
    found = _error_fields(body)
    text = f"HTTP {response.status}"
    if found["Code"]:
        text += f" {found['Code']}"
    if found["Message"]:
        text += f": {found['Message']}"
    return store.redact(text)


class _Retry(Exception):
    """A failure worth another attempt; its text is already safe."""


class _Stopped(Exception):
    """Another part failed: this one is not sent."""


def _with_retries(store, what, attempt, on_retry=None, stop=None):
    """Runs `attempt()` up to `store.attempts` times on connection errors
    and 5xx, with a pause of 1, 2, 4, 8 s between them."""
    attempts = store.attempts
    for n in range(1, attempts + 1):
        if stop is not None and stop.is_set():
            raise _Stopped()
        try:
            return attempt()
        except (_Retry, PhaseError, *_CONNECTION_ERRORS) as error:
            reason = store.redact(str(error) if isinstance(error, _Retry) else describe(error))
            if n == attempts:
                raise StoreError(f"{what}: {reason}, after {attempts} attempts") from None
            delay = min(2 ** (n - 1), 8)
            print(f"ci-store: {what}: {reason}; attempt {n + 1} of {attempts} in {delay} s",
                  file=sys.stderr, flush=True)
            if on_retry is not None:
                on_retry()
            time.sleep(delay)


def _expect_ok(store, what, response, ok=(200,)):
    """Raises on an answer that is not `ok`: a 5xx is worth another
    attempt, anything else is final."""
    if response.status >= 500:
        raise _Retry(_error_text(store, response))
    if response.status not in ok:
        raise StoreError(f"{what}: {_error_text(store, response)}")


# --- put -------------------------------------------------------------------


class _Slice:
    """`length` bytes of a file from `offset`, read in chunks: one part of a
    multipart upload, never held whole in memory."""

    def __init__(self, source, offset, length):
        self._file = open(source, "rb")
        self._file.seek(offset)
        self._left = length

    def read(self, size=-1):
        if self._left <= 0:
            return b""
        size = self._left if size is None or size < 0 else min(size, self._left)
        data = self._file.read(size)
        self._left -= len(data)
        return data

    def close(self):
        self._file.close()


def part_size(size, wanted):
    """The part size for a file: `wanted`, raised (to a whole MiB) when the
    file would need more than 10,000 parts."""
    least = -(-size // MAX_PARTS)
    if least <= wanted:
        return wanted
    raised = -(-least // MIB) * MIB
    if raised > MAX_PART_BYTES:
        raise StoreError(f"a file of {size} bytes needs parts above 5 GiB")
    return raised


def put(store, source, key):
    size = os.path.getsize(source)
    path = store.path(key)
    what = f"put {store.full_key(key)}"
    started = time.monotonic()
    if size <= store.part_bytes:
        resent = _put_single(store, source, size, path, what)
        parts = 1
    else:
        parts, resent = _put_multipart(store, source, size, path, what)
    _report(what, size, time.monotonic() - started, parts, resent)


def _put_single(store, source, size, path, what):
    resent = []

    def attempt():
        body = _Slice(source, 0, size)
        try:
            conn, response = _exchange(store, "PUT", path, body=body,
                                       extra={"Content-Length": str(size)})
        finally:
            body.close()
        try:
            _expect_ok(store, what, response)
            _read(response)
        finally:
            conn.close()

    _with_retries(store, what, attempt, on_retry=lambda: resent.append(1))
    return len(resent)


def _put_multipart(store, source, size, path, what):
    part_bytes = part_size(size, store.part_bytes)
    count = -(-size // part_bytes)
    upload_id = _create_upload(store, path, what)
    try:
        etags, resent = _upload_parts(store, source, size, path, what, upload_id, part_bytes,
                                      count)
        _complete_upload(store, path, what, upload_id, etags)
    except BaseException:
        _abort_upload(store, path, what, upload_id)
        raise
    return count, resent


def _create_upload(store, path, what):
    def attempt():
        conn, response = _exchange(store, "POST", path, [("uploads", "")],
                                   extra={"Content-Length": "0"})
        try:
            _expect_ok(store, f"{what}: starting the upload", response)
            body = _read(response, MAX_ERROR_BODY).decode("utf-8", "replace")
        finally:
            conn.close()
        match = re.search(r"<UploadId>(.*?)</UploadId>", body, re.S)
        if not match or not match.group(1).strip():
            raise StoreError(f"{what}: the store gave no upload id")
        return xml_unescape(match.group(1).strip())

    return _with_retries(store, f"{what}: starting the upload", attempt)


def _upload_parts(store, source, size, path, what, upload_id, part_bytes, count):
    """Sends the parts, `store.parallel` at a time; returns their ETags in
    order and how many were sent again. The first part that fails for good
    stops the ones not yet sent."""
    stop = threading.Event()
    lock = threading.Lock()
    resent = [0]

    def count_retry():
        with lock:
            resent[0] += 1

    def send(number):
        offset = (number - 1) * part_bytes
        length = min(part_bytes, size - offset)
        part_what = f"{what}: part {number} of {count}"
        params = [("partNumber", str(number)), ("uploadId", upload_id)]

        def attempt():
            body = _Slice(source, offset, length)
            try:
                conn, response = _exchange(store, "PUT", path, params, body=body,
                                           extra={"Content-Length": str(length)})
            finally:
                body.close()
            try:
                _expect_ok(store, part_what, response)
                _read(response)
                etag = response.getheader("ETag")
            finally:
                conn.close()
            if not etag:
                raise StoreError(f"{part_what}: the store gave no ETag")
            return etag

        try:
            return _with_retries(store, part_what, attempt, on_retry=count_retry, stop=stop)
        except BaseException:
            stop.set()
            raise

    with concurrent.futures.ThreadPoolExecutor(max_workers=store.parallel) as pool:
        futures = [pool.submit(send, n) for n in range(1, count + 1)]
        concurrent.futures.wait(futures, return_when=concurrent.futures.FIRST_EXCEPTION)
        stop_and_wait = [f for f in futures if not f.done()]
        if stop.is_set():
            for f in stop_and_wait:
                f.cancel()
        errors = [f.exception() for f in futures
                  if f.done() and not f.cancelled() and f.exception() is not None]
        first = next((e for e in errors if not isinstance(e, _Stopped)), None)
        if first is not None:
            raise first
        etags = [f.result() for f in futures]
    return etags, resent[0]


def complete_body(etags):
    parts = "".join(f"<Part><PartNumber>{n}</PartNumber><ETag>{xml_escape(etag)}</ETag></Part>"
                    for n, etag in enumerate(etags, start=1))
    return f"<CompleteMultipartUpload>{parts}</CompleteMultipartUpload>".encode("utf-8")


def _complete_upload(store, path, what, upload_id, etags):
    body = complete_body(etags)
    step = f"{what}: completing the upload"

    def attempt():
        conn, response = _exchange(store, "POST", path, [("uploadId", upload_id)], body=body,
                                   extra={"Content-Length": str(len(body)),
                                          "Content-Type": "application/xml"})
        try:
            _expect_ok(store, step, response)
            answer = _read(response, MAX_ERROR_BODY).decode("utf-8", "replace")
        finally:
            conn.close()
        # The store may answer 200 and then report a failure in the body.
        if "<Error>" in answer:
            raise _Retry(_error_text(store, response, answer) + " (in a 200 answer)")

    _with_retries(store, step, attempt)


def _abort_upload(store, path, what, upload_id):
    """One attempt, best effort: the credentials may not hold that right,
    and the store's lifecycle removes an unfinished upload anyway. Never
    hides the failure that called it."""
    try:
        conn, response = _exchange(store, "DELETE", path, [("uploadId", upload_id)])
        try:
            if response.status in (200, 204):
                _read(response)
                print(f"ci-store: {what}: the unfinished upload was aborted", file=sys.stderr,
                      flush=True)
                return
            text = _error_text(store, response)
        finally:
            conn.close()
    except BaseException as error:  # noqa: BLE001 - best effort, the real error follows
        text = store.redact(describe(error))
    print(f"ci-store: {what}: aborting the unfinished upload failed ({text}); "
          "the store's lifecycle removes it", file=sys.stderr, flush=True)


# --- get -------------------------------------------------------------------


_CONTENT_RANGE = re.compile(r"bytes (\d+)-(\d+)/(\d+)$")


def get(store, key, destination):
    path = store.path(key)
    what = f"get {store.full_key(key)}"
    directory = os.path.dirname(os.path.abspath(destination))
    if not os.path.isdir(directory):
        raise StoreError(f"{what}: no directory {directory}")
    fd, partial = tempfile.mkstemp(dir=directory, prefix=".ci-store-", suffix=".partial")
    # What arrived so far, kept across attempts: a lost connection continues
    # from there with a Range request on the same object (If-Match).
    state = {"received": 0, "total": None, "etag": None, "resumed": 0}

    def restart(out):
        out.seek(0)
        out.truncate()
        state.update(received=0, total=None, etag=None)

    def attempt(out):
        resuming = state["received"] > 0
        extra = None
        if resuming:
            extra = {"Range": f"bytes={state['received']}-"}
            if state["etag"]:
                extra["If-Match"] = state["etag"]
            state["resumed"] += 1
        conn, response = _exchange(store, "GET", path, extra=extra)
        try:
            if resuming and response.status == 412:
                restart(out)
                raise _Retry("the object changed since the first bytes; from the start")
            _expect_ok(store, what, response, ok=(200, 206) if resuming else (200,))
            length = response.getheader("Content-Length")
            if length is None or not length.isdigit():
                raise StoreError(f"{what}: the response has no Content-Length")
            if response.status == 206:
                match = _CONTENT_RANGE.match(response.getheader("Content-Range") or "")
                start, end, total = (int(g) for g in match.groups()) if match else (-1, -1, -1)
                if (start != state["received"] or total != state["total"] or end != total - 1
                        or int(length) != end - start + 1):
                    restart(out)
                    raise _Retry("the store answered another range; from the start")
            else:
                if resuming:
                    restart(out)
                state["total"] = int(length)
                state["etag"] = response.getheader("ETag")
            while True:
                chunk = _read(response, CHUNK)
                if not chunk:
                    break
                out.write(chunk)
                state["received"] += len(chunk)
            out.flush()
        finally:
            conn.close()
        if state["received"] != state["total"]:
            if state["received"] > state["total"]:
                restart(out)
            raise _Retry(f"{state['received']} of {state['total']} bytes received")
        return state["received"]

    started = time.monotonic()
    try:
        with os.fdopen(fd, "wb") as out:
            size = _with_retries(store, what, lambda: attempt(out))
        os.replace(partial, destination)
    finally:
        if os.path.exists(partial):
            os.unlink(partial)
    _report(what, size, time.monotonic() - started, resumed=state["resumed"])


# --- check -----------------------------------------------------------------


def check(store, key):
    """Writes a few bytes at `key` and reads them back, with fewer attempts
    and a shorter wait for an answer: a dead path fails in about a minute."""
    store.attempts = min(store.attempts, CHECK_ATTEMPTS)
    store.io_timeout = min(store.io_timeout, CHECK_IO_TIMEOUT)
    payload = f"ci-store check {_amz_date()}\n".encode("ascii")
    with tempfile.TemporaryDirectory(prefix="ci-store-check-") as scratch:
        sent = os.path.join(scratch, "sent")
        back = os.path.join(scratch, "back")
        with open(sent, "wb") as f:
            f.write(payload)
        put(store, sent, key)
        get(store, key, back)
        with open(back, "rb") as f:
            if f.read() != payload:
                raise StoreError(f"check {store.full_key(key)}: read back other bytes than written")
    print(f"ci-store: the runner's object store answers ({store.addressing} addressing, "
          f"prefix {store.prefix})", flush=True)


def _report(what, size, seconds, parts=None, resent=0, resumed=0):
    rate = size / seconds / 1e6 if seconds > 0 else 0.0
    line = f"ci-store: {what}: {size} bytes in {seconds:.1f} s ({rate:.0f} MB/s)"
    if parts is not None:
        line += f", {parts} part{'s' if parts != 1 else ''}, {resent} sent again"
    if resumed:
        line += f", resumed {resumed} time{'s' if resumed != 1 else ''}"
    print(line, flush=True)


USAGE = "usage: ci-store.py check <key> | put <file> <key> | get <key> <file>"


def main(argv, env):
    if len(argv) == 2 and argv[0] == "check":
        command = lambda store: check(store, argv[1])  # noqa: E731
    elif len(argv) == 3 and argv[0] == "put":
        command = lambda store: put(store, argv[1], argv[2])  # noqa: E731
    elif len(argv) == 3 and argv[0] == "get":
        command = lambda store: get(store, argv[1], argv[2])  # noqa: E731
    else:
        print(USAGE, file=sys.stderr)
        return 2
    store = None
    try:
        store = store_from_env(env)
        command(store)
        return 0
    except StoreError as error:
        text = store.redact(str(error)) if store else str(error)
        print(f"ci-store: {text}", file=sys.stderr)
        return 1
    except KeyboardInterrupt:
        return 130
    except BaseException as error:  # noqa: BLE001 - no traceback: it could quote a header
        text = describe(error)
        print(f"ci-store: {store.redact(text) if store else text}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:], os.environ))
