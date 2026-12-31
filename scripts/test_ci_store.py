# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
"""Tests of scripts/ci-store.py: python3 -m unittest discover -s scripts -p 'test_*.py'

The signing vectors are the examples published in the S3 API reference
("Signature Calculations for the Authorization Header: Transferring Payload in
a Single Chunk" and "Authenticating Requests: Using Query Parameters"), with
its documented example key pair: public documentation values, not secrets.
"""

import contextlib
import hashlib
import http.client
import importlib.util
import io
import os
import re
import socket
import tempfile
import threading
import time
import unittest
from unittest import mock

_SPEC = importlib.util.spec_from_file_location(
    "ci_store", os.path.join(os.path.dirname(os.path.abspath(__file__)), "ci-store.py"))
ci_store = importlib.util.module_from_spec(_SPEC)
_SPEC.loader.exec_module(ci_store)

EXAMPLE_KEY_ID = "AKIAIOSFODNN7EXAMPLE"
EXAMPLE_SECRET = "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY"
EXAMPLE_DATE = "20130524T000000Z"
EXAMPLE_HOST = "examplebucket.s3.amazonaws.com"
EMPTY_SHA256 = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"


def example_signature(method, uri, query, headers, payload_hash):
    request = ci_store.canonical_request(method, uri, query, headers, payload_hash)
    return ci_store.signature(EXAMPLE_SECRET, EXAMPLE_DATE, "us-east-1", request)


class PublishedExamples(unittest.TestCase):
    def test_get_object(self):
        headers = {"Host": EXAMPLE_HOST, "Range": "bytes=0-9",
                   "x-amz-content-sha256": EMPTY_SHA256, "x-amz-date": EXAMPLE_DATE}
        request = ci_store.canonical_request("GET", "/test.txt", "", headers, EMPTY_SHA256)
        self.assertEqual(
            ci_store.string_to_sign(EXAMPLE_DATE, "20130524/us-east-1/s3/aws4_request", request),
            "AWS4-HMAC-SHA256\n20130524T000000Z\n20130524/us-east-1/s3/aws4_request\n"
            "7344ae5b7ee6c3e7e6b0fe0640412a37625d1fbfff95c48bbb2dc43964946972")
        self.assertEqual(
            ci_store.authorization(EXAMPLE_KEY_ID, EXAMPLE_SECRET, "us-east-1", EXAMPLE_DATE,
                                   "GET", "/test.txt", "", headers, EMPTY_SHA256),
            "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request, "
            "SignedHeaders=host;range;x-amz-content-sha256;x-amz-date, "
            "Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41")

    def test_put_object(self):
        payload = hashlib.sha256(b"Welcome to Amazon S3.").hexdigest()
        uri = "/" + ci_store.uri_encode("test$file.text", True)
        self.assertEqual(uri, "/test%24file.text")
        headers = {"Date": "Fri, 24 May 2013 00:00:00 GMT", "Host": EXAMPLE_HOST,
                   "x-amz-content-sha256": payload, "x-amz-date": EXAMPLE_DATE,
                   "x-amz-storage-class": "REDUCED_REDUNDANCY"}
        self.assertEqual(example_signature("PUT", uri, "", headers, payload),
                         "98ad721746da40c64f1a55b78f14c238d841ea1380cd77a1b5971af0ece108bd")

    def test_get_bucket_lifecycle(self):
        headers = {"Host": EXAMPLE_HOST, "x-amz-content-sha256": EMPTY_SHA256,
                   "x-amz-date": EXAMPLE_DATE}
        query = ci_store.canonical_query([("lifecycle", "")])
        self.assertEqual(query, "lifecycle=")
        self.assertEqual(example_signature("GET", "/", query, headers, EMPTY_SHA256),
                         "fea454ca298b7da1c68078a5d1bdbfbbe0d65c699e0f91ac7a200a0136783543")

    def test_list_objects(self):
        headers = {"Host": EXAMPLE_HOST, "x-amz-content-sha256": EMPTY_SHA256,
                   "x-amz-date": EXAMPLE_DATE}
        query = ci_store.canonical_query([("prefix", "J"), ("max-keys", "2")])
        self.assertEqual(query, "max-keys=2&prefix=J")
        self.assertEqual(example_signature("GET", "/", query, headers, EMPTY_SHA256),
                         "34b48302e7b5fa45bde8084f4b7868a86f0a534bc59db6670ed5711ef69dc6f7")

    def test_presigned_get_signs_an_unsigned_payload(self):
        # The query-parameter example: the one published signature over
        # UNSIGNED-PAYLOAD.
        query = ci_store.canonical_query([
            ("X-Amz-Algorithm", "AWS4-HMAC-SHA256"),
            ("X-Amz-Credential", "AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request"),
            ("X-Amz-Date", EXAMPLE_DATE),
            ("X-Amz-Expires", "86400"),
            ("X-Amz-SignedHeaders", "host"),
        ])
        self.assertIn("X-Amz-Credential=AKIAIOSFODNN7EXAMPLE%2F20130524%2Fus-east-1%2Fs3%2F"
                      "aws4_request", query)
        self.assertEqual(
            example_signature("GET", "/test.txt", query, {"Host": EXAMPLE_HOST}, "UNSIGNED-PAYLOAD"),
            "aeeed9bbccd4d02ee5c0109b86d86835f995330da4c265957d157751f604d404")


class CanonicalRequest(unittest.TestCase):
    def test_unsigned_payload_put(self):
        headers = {"Host": "b.s3.eu-west-3.amazonaws.com",
                   "x-amz-content-sha256": "UNSIGNED-PAYLOAD",
                   "x-amz-date": "20261205T101500Z"}
        self.assertEqual(
            ci_store.canonical_request("PUT", "/test-archive/o/r/42/test-archive.tar.zst", "",
                                       headers, "UNSIGNED-PAYLOAD"),
            "PUT\n/test-archive/o/r/42/test-archive.tar.zst\n\n"
            "host:b.s3.eu-west-3.amazonaws.com\n"
            "x-amz-content-sha256:UNSIGNED-PAYLOAD\n"
            "x-amz-date:20261205T101500Z\n\n"
            "host;x-amz-content-sha256;x-amz-date\n"
            "UNSIGNED-PAYLOAD")

    def test_header_values_are_trimmed_and_names_lowered(self):
        block, signed = ci_store.canonical_headers({"X-Amz-Meta-A": "  a   b ", "Host": "h"})
        self.assertEqual(block, "host:h\nx-amz-meta-a:a b\n")
        self.assertEqual(signed, "host;x-amz-meta-a")

    def test_request_headers_sign_unsigned_payload(self):
        store = ci_store.Store("b", "eu-west-3", None, "K", "S", "pre")
        with mock.patch.object(ci_store, "_amz_date", return_value="20261205T101500Z"):
            headers = ci_store.signed_headers(store, "PUT", "/pre/k",
                                              extra={"Content-Length": "3"})
        self.assertEqual(headers["x-amz-content-sha256"], "UNSIGNED-PAYLOAD")
        self.assertEqual(headers["Host"], "b.s3.eu-west-3.amazonaws.com")
        self.assertEqual(headers["Content-Length"], "3")
        request = ci_store.canonical_request(
            "PUT", "/pre/k", "",
            {"host": "b.s3.eu-west-3.amazonaws.com", "x-amz-content-sha256": "UNSIGNED-PAYLOAD",
             "x-amz-date": "20261205T101500Z"}, "UNSIGNED-PAYLOAD")
        expected = ci_store.signature("S", "20261205T101500Z", "eu-west-3", request)
        self.assertTrue(headers["Authorization"].endswith("Signature=" + expected))
        self.assertIn("Credential=K/20261205/eu-west-3/s3/aws4_request", headers["Authorization"])


class Addressing(unittest.TestCase):
    def test_regional_aws_host_without_endpoint(self):
        store = ci_store.Store("my-bucket", "eu-west-3", None, "K", "S", "test-archive")
        self.assertEqual(store.host, "my-bucket.s3.eu-west-3.amazonaws.com")
        self.assertEqual(store.path("o/r/7/a.tar.zst"), "/test-archive/o/r/7/a.tar.zst")

    def test_dotted_bucket_is_path_style_on_the_regional_host(self):
        store = ci_store.Store("my.bucket", "eu-west-3", None, "K", "S", "pre")
        self.assertEqual(store.host, "s3.eu-west-3.amazonaws.com")
        self.assertEqual(store.path("k"), "/my.bucket/pre/k")

    def test_endpoint_is_path_style(self):
        store = ci_store.Store("bkt", None, "https://store.example:9000/base/", "K", "S", "pre")
        self.assertEqual(store.host, "store.example:9000")
        self.assertEqual(store.region, "us-east-1")
        self.assertEqual(store.path("k"), "/base/bkt/pre/k")

    def test_endpoint_without_scheme_is_https(self):
        store = ci_store.Store("bkt", "auto", "store.example", "K", "S", "pre")
        self.assertEqual((store.host, store.region), ("store.example", "auto"))
        self.assertEqual(store.path("k"), "/bkt/pre/k")

    def test_plain_http_is_refused(self):
        with self.assertRaises(ci_store.StoreError):
            ci_store.Store("bkt", "r", "http://store.example", "K", "S", "pre")

    def test_no_region_and_no_endpoint_is_refused(self):
        with self.assertRaises(ci_store.StoreError):
            ci_store.Store("bkt", None, None, "K", "S", "pre")


class KeyEncoding(unittest.TestCase):
    def setUp(self):
        self.store = ci_store.Store("b", "r", None, "K", "S", "/test-archive/")

    def test_reserved_characters_are_encoded_and_slashes_kept(self):
        self.assertEqual(self.store.path("a b/c+d/e~f_g-h.i/$=&"),
                         "/test-archive/a%20b/c%2Bd/e~f_g-h.i/%24%3D%26")

    def test_utf8_is_percent_encoded_in_upper_case(self):
        self.assertEqual(self.store.path("café"), "/test-archive/caf%C3%A9")

    def test_empty_absolute_and_dot_segments_are_refused(self):
        for key in ("", "/abs", "a//b", "a/./b", "a/../b", "a/"):
            with self.subTest(key=key), self.assertRaises(ci_store.StoreError):
                self.store.path(key)


# The compile cache's store, as linux-host exports it.
CACHE_ENV = {
    "SCCACHE_BUCKET": "cache-bucket",
    "SCCACHE_REGION": "eu-west-3",
    "SCCACHE_ENDPOINT": "https://cache.example",
    "AWS_ACCESS_KEY_ID": "CACHEKEYID",
    "AWS_SECRET_ACCESS_KEY": "cache/secret+value",
}


class StoreFromEnvironment(unittest.TestCase):
    def test_a_bucket_given_alone_takes_credentials_and_region_of_the_compile_cache(self):
        store = ci_store.store_from_env(dict(CACHE_ENV, TUILE_CI_STORE_BUCKET="archive-bucket"))
        self.assertEqual((store.bucket, store.region, store.endpoint, store.key_id, store.secret,
                          store.prefix),
                         ("archive-bucket", "eu-west-3", None, "CACHEKEYID",
                          "cache/secret+value", "test-archive"))
        # Never the cache's endpoint: the bucket's regional AWS host.
        self.assertEqual(store.host, "archive-bucket.s3.eu-west-3.amazonaws.com")
        self.assertEqual(store.path("o/r/7/test-archive.tar.zst"),
                         "/test-archive/o/r/7/test-archive.tar.zst")

    def test_the_bucket_never_falls_back_to_the_compile_cache(self):
        with self.assertRaises(ci_store.StoreError) as raised:
            ci_store.store_from_env(dict(CACHE_ENV))
        self.assertEqual(str(raised.exception),
                         "the runner's object store is not configured; the job must be given "
                         "TUILE_CI_STORE_BUCKET")

    def test_an_empty_variable_counts_as_absent(self):
        with self.assertRaises(ci_store.StoreError) as raised:
            ci_store.store_from_env(dict(CACHE_ENV, TUILE_CI_STORE_BUCKET=""))
        self.assertIn("TUILE_CI_STORE_BUCKET", str(raised.exception))
        store = ci_store.store_from_env(dict(
            CACHE_ENV, TUILE_CI_STORE_BUCKET="a", TUILE_CI_STORE_REGION="",
            TUILE_CI_STORE_KEY_ID="", TUILE_CI_STORE_SECRET="", TUILE_CI_STORE_ENDPOINT="",
            TUILE_CI_STORE_PREFIX=""))
        self.assertEqual((store.region, store.endpoint, store.key_id, store.secret, store.prefix),
                         ("eu-west-3", None, "CACHEKEYID", "cache/secret+value", "test-archive"))

    def test_everything_given_wins_over_the_compile_cache(self):
        store = ci_store.store_from_env(dict(
            CACHE_ENV,
            TUILE_CI_STORE_BUCKET="a", TUILE_CI_STORE_REGION="auto",
            TUILE_CI_STORE_ENDPOINT="https://archive.example", TUILE_CI_STORE_KEY_ID="AK",
            TUILE_CI_STORE_SECRET="AS", TUILE_CI_STORE_PREFIX="other"))
        self.assertEqual((store.bucket, store.region, store.endpoint, store.key_id, store.secret,
                          store.prefix, store.host),
                         ("a", "auto", "https://archive.example", "AK", "AS", "other",
                          "archive.example"))

    def test_nothing_at_all_names_every_variable_in_one_line(self):
        with self.assertRaises(ci_store.StoreError) as raised:
            ci_store.store_from_env({})
        text = str(raised.exception)
        self.assertNotIn("\n", text)
        for name in ("TUILE_CI_STORE_BUCKET", "TUILE_CI_STORE_KEY_ID", "AWS_ACCESS_KEY_ID",
                     "TUILE_CI_STORE_SECRET", "AWS_SECRET_ACCESS_KEY", "TUILE_CI_STORE_REGION",
                     "SCCACHE_REGION"):
            self.assertIn(name, text)
        self.assertNotIn("SCCACHE_BUCKET", text)

    def test_the_repr_shows_no_credential(self):
        store = ci_store.store_from_env(dict(CACHE_ENV, TUILE_CI_STORE_BUCKET="a"))
        self.assertNotIn("CACHEKEYID", repr(store))
        self.assertNotIn("cache/secret+value", repr(store))


# --- A fake store connection, to see what goes out and what is printed ---

class FakeResponse:
    def __init__(self, status, body=b"", headers=None):
        self.status = status
        self._body = io.BytesIO(body)
        self._headers = headers or {}

    def read(self, n=-1):
        return self._body.read(n)

    def getheader(self, name):
        return self._headers.get(name)


class FakeConnection:
    """Answers each request with the next of `responses` (an exception is
    raised instead) and records what was sent."""
    responses = []
    sent = []

    def __init__(self, *args, **kwargs):
        pass

    def request(self, method, path, body=None, headers=None):
        streamed = body.read() if hasattr(body, "read") else body
        FakeConnection.sent.append((method, path, dict(headers or {}), body, streamed))
        self._next = FakeConnection.responses.pop(0)
        if isinstance(self._next, BaseException):
            raise self._next

    def getresponse(self):
        return self._next

    def close(self):
        pass


SECRET_ENV = dict(CACHE_ENV, TUILE_CI_STORE_BUCKET="archive-bucket",
                  AWS_ACCESS_KEY_ID="LEAKYKEYID", AWS_SECRET_ACCESS_KEY="leaky/secret")
# What a store may echo in an error body: the key id and the string it signed.
LEAKY_BODY = (b"<?xml version='1.0'?><Error><Code>SignatureDoesNotMatch</Code>"
              b"<Message>The request signature we calculated does not match LEAKYKEYID</Message>"
              b"<AWSAccessKeyId>LEAKYKEYID</AWSAccessKeyId>"
              b"<StringToSign>AWS4-HMAC-SHA256 leaky/secret</StringToSign></Error>")


class AgainstAFakeStore(unittest.TestCase):
    def setUp(self):
        FakeConnection.responses = []
        FakeConnection.sent = []
        patches = [mock.patch.object(ci_store, "_connect", lambda store: FakeConnection()),
                   mock.patch.object(ci_store.time, "sleep", lambda s: None)]
        for p in patches:
            p.start()
            self.addCleanup(p.stop)
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)

    def run_main(self, *argv, env=SECRET_ENV):
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = ci_store.main(list(argv), env)
        return code, out.getvalue() + err.getvalue()

    def assert_no_credential(self, text):
        for leak in ("LEAKYKEYID", "leaky/secret", "Signature=", "AWS4-HMAC-SHA256",
                     "Authorization", "Credential="):
            self.assertNotIn(leak, text)

    def file(self, content):
        path = os.path.join(self.dir.name, "archive")
        with open(path, "wb") as f:
            f.write(content)
        return path

    def test_put_streams_the_file_with_its_length(self):
        FakeConnection.responses = [FakeResponse(200)]
        code, text = self.run_main("put", self.file(b"abc"), "o/r/42/test-archive.tar.zst")
        self.assertEqual(code, 0, text)
        method, path, headers, body, streamed = FakeConnection.sent[0]
        self.assertEqual((method, path), ("PUT", "/test-archive/o/r/42/test-archive.tar.zst"))
        self.assertEqual(headers["Content-Length"], "3")
        self.assertEqual(headers["x-amz-content-sha256"], "UNSIGNED-PAYLOAD")
        self.assertTrue(hasattr(body, "read"), "the body is the open file, not its bytes")
        self.assertEqual(streamed, b"abc")
        self.assertIn("3 bytes in", text)
        self.assert_no_credential(text)

    def test_a_refused_put_prints_status_code_and_message_only(self):
        FakeConnection.responses = [FakeResponse(403, LEAKY_BODY)]
        code, text = self.run_main("put", self.file(b"abc"), "k")
        self.assertEqual(code, 1)
        self.assertIn("HTTP 403 SignatureDoesNotMatch", text)
        self.assert_no_credential(text)

    def test_5xx_and_connection_errors_are_retried_then_fail(self):
        FakeConnection.responses = [FakeResponse(503, LEAKY_BODY),
                                    ConnectionResetError(104, "reset by peer leaky/secret")]
        FakeConnection.responses += [ConnectionResetError(104, "reset")] * 3
        code, text = self.run_main("put", self.file(b"abc"), "k")
        self.assertEqual(code, 1)
        self.assertEqual(len(FakeConnection.sent), ci_store.ATTEMPTS)
        self.assertIn("after 5 attempts", text)
        self.assert_no_credential(text)

    def test_a_retried_put_sends_the_whole_file_again(self):
        FakeConnection.responses = [FakeResponse(500), FakeResponse(200)]
        code, text = self.run_main("put", self.file(b"abc"), "k")
        self.assertEqual(code, 0, text)
        self.assertEqual([s[4] for s in FakeConnection.sent], [b"abc", b"abc"])

    def test_an_unexpected_exception_prints_its_type_only(self):
        FakeConnection.responses = [ValueError("Invalid header AWS4-HMAC-SHA256 Signature=00 "
                                               "leaky/secret LEAKYKEYID")]
        code, text = self.run_main("put", self.file(b"abc"), "k")
        self.assertEqual(code, 1)
        self.assertIn("ValueError", text)
        self.assert_no_credential(text)

    def test_get_writes_the_file_whole(self):
        FakeConnection.responses = [FakeResponse(200, b"hello", {"Content-Length": "5"})]
        target = os.path.join(self.dir.name, "out")
        code, text = self.run_main("get", "o/r/1/a", target)
        self.assertEqual(code, 0, text)
        with open(target, "rb") as f:
            self.assertEqual(f.read(), b"hello")
        self.assertEqual(FakeConnection.sent[0][:2], ("GET", "/test-archive/o/r/1/a"))
        self.assertEqual(os.listdir(self.dir.name), ["out"])

    def test_a_short_get_leaves_no_file(self):
        FakeConnection.responses = [FakeResponse(200, b"hel", {"Content-Length": "5"})
                                    for _ in range(5)]
        target = os.path.join(self.dir.name, "out")
        code, text = self.run_main("get", "k", target)
        self.assertEqual(code, 1)
        self.assertIn("3 of 5 bytes received", text)
        self.assertEqual(os.listdir(self.dir.name), [])

    def test_a_missing_object_fails_at_once(self):
        FakeConnection.responses = [FakeResponse(404, b"<Error><Code>NoSuchKey</Code>"
                                                      b"<Message>gone</Message></Error>")]
        code, text = self.run_main("get", "k", os.path.join(self.dir.name, "out"))
        self.assertEqual(code, 1)
        self.assertEqual(len(FakeConnection.sent), 1)
        self.assertIn("HTTP 404 NoSuchKey: gone", text)

    def test_check_writes_and_reads_back(self):
        stored = []

        class Echo(FakeConnection):
            def request(self, method, path, body=None, headers=None):
                if method == "PUT":
                    stored.append(body.read())
                    self._next = FakeResponse(200)
                else:
                    self._next = FakeResponse(200, stored[0],
                                              {"Content-Length": str(len(stored[0]))})

        with mock.patch.object(ci_store, "_connect", lambda store: Echo()):
            code, text = self.run_main("check", "o/r/1/check")
        self.assertEqual(code, 0, text)
        self.assertIn("answers", text)

    def test_no_store_is_one_line_and_exit_1(self):
        code, text = self.run_main("check", "k", env={})
        self.assertEqual(code, 1)
        self.assertEqual(text.count("\n"), 1)
        self.assertIn("TUILE_CI_STORE_BUCKET", text)



class QueryStrings(unittest.TestCase):
    def test_a_name_without_value_is_signed_with_equals_and_sent_alone(self):
        self.assertEqual(ci_store.canonical_query([("uploads", "")]), "uploads=")
        self.assertEqual(ci_store.wire_query([("uploads", "")]), "uploads")

    def test_part_query_is_sorted_and_encoded_the_same_both_ways(self):
        params = [("uploadId", "a/b+c=="), ("partNumber", "7")]
        self.assertEqual(ci_store.canonical_query(params), "partNumber=7&uploadId=a%2Fb%2Bc%3D%3D")
        self.assertEqual(ci_store.wire_query(params), "partNumber=7&uploadId=a%2Fb%2Bc%3D%3D")

    def test_the_signature_covers_the_query(self):
        store = ci_store.Store("b", "eu-west-3", None, "K", "S", "pre")
        with mock.patch.object(ci_store, "_amz_date", return_value="20261205T101500Z"):
            with_query = ci_store.signed_headers(store, "POST", "/pre/k", "uploads=")
            without = ci_store.signed_headers(store, "POST", "/pre/k", "")
        request = ci_store.canonical_request(
            "POST", "/pre/k", "uploads=",
            {"host": store.host, "x-amz-content-sha256": "UNSIGNED-PAYLOAD",
             "x-amz-date": "20261205T101500Z"}, "UNSIGNED-PAYLOAD")
        expected = ci_store.signature("S", "20261205T101500Z", "eu-west-3", request)
        self.assertTrue(with_query["Authorization"].endswith("Signature=" + expected))
        self.assertNotEqual(with_query["Authorization"], without["Authorization"])


class Tuning(unittest.TestCase):
    ENV = dict(CACHE_ENV, TUILE_CI_STORE_BUCKET="a")

    def test_defaults(self):
        store = ci_store.store_from_env(dict(self.ENV))
        self.assertEqual((store.part_bytes, store.parallel, store.connect_timeout,
                          store.io_timeout), (32 * 1024 * 1024, 4, 10.0, 120.0))

    def test_given_values(self):
        store = ci_store.store_from_env(dict(
            self.ENV, TUILE_CI_STORE_PART_BYTES="8388608", TUILE_CI_STORE_PARALLEL="2",
            TUILE_CI_STORE_CONNECT_TIMEOUT="2.5", TUILE_CI_STORE_IO_TIMEOUT="30"))
        self.assertEqual((store.part_bytes, store.parallel, store.connect_timeout,
                          store.io_timeout), (8388608, 2, 2.5, 30.0))

    def test_invalid_values_are_a_clear_error(self):
        for variable, value in (("TUILE_CI_STORE_PART_BYTES", "abc"),
                                ("TUILE_CI_STORE_PART_BYTES", "1048576"),
                                ("TUILE_CI_STORE_PART_BYTES", "32MiB"),
                                ("TUILE_CI_STORE_PARALLEL", "0"),
                                ("TUILE_CI_STORE_PARALLEL", "1.5"),
                                ("TUILE_CI_STORE_CONNECT_TIMEOUT", "nan"),
                                ("TUILE_CI_STORE_IO_TIMEOUT", "-1")):
            with self.subTest(variable=variable, value=value):
                with self.assertRaises(ci_store.StoreError) as raised:
                    ci_store.store_from_env(dict(self.ENV, **{variable: value}))
                self.assertIn(variable + " must be", str(raised.exception))

    def test_the_part_size_rises_past_ten_thousand_parts(self):
        mib = 1024 * 1024
        self.assertEqual(ci_store.part_size(100 * mib, 32 * mib), 32 * mib)
        size = 10_000 * 32 * mib + 1
        part = ci_store.part_size(size, 32 * mib)
        self.assertEqual(part, 33 * mib)
        self.assertLessEqual(-(-size // part), 10_000)


class FakeS3:
    """A thread-safe fake of the store's multipart API. `fail_part` maps a
    part number to the answers it gets before a 200; `complete` and `abort`
    are the answers to those requests."""

    def __init__(self, fail_part=None, complete=None, abort=None):
        self.lock = threading.Lock()
        self.fail_part = {k: list(v) for k, v in (fail_part or {}).items()}
        self.complete = list(complete or [])
        self.abort = abort or FakeResponse(204)
        self.parts = {}
        self.part_sends = {}
        self.requests = []
        self.object = None

    def connection(self):
        fake = self

        class Conn:
            def request(self, method, url, body=None, headers=None):
                path, _, query = url.partition("?")
                params = dict(p.partition("=")[::2] for p in query.split("&") if p)
                with fake.lock:
                    fake.requests.append((method, path, query, dict(headers)))
                self._next = fake.answer(method, params, body, headers)

            def getresponse(self):
                return self._next

            def close(self):
                pass

        return Conn()

    def answer(self, method, params, body, headers):
        if method == "POST" and "uploads" in params:
            return FakeResponse(200, b"<InitiateMultipartUploadResult><UploadId>up&amp;1"
                                     b"</UploadId></InitiateMultipartUploadResult>")
        if method == "PUT" and "partNumber" in params:
            assert params["uploadId"] == "up%261", params
            number = int(params["partNumber"])
            assert hasattr(body, "read"), "a part is streamed from the file"
            data = body.read()
            assert len(data) == int(headers["Content-Length"])
            with self.lock:
                self.part_sends[number] = self.part_sends.get(number, 0) + 1
                pending = self.fail_part.get(number)
                if pending:
                    return pending.pop(0)
                self.parts[number] = data
            return FakeResponse(200, headers={"ETag": f'"etag-{number}"'})
        if method == "POST" and "uploadId" in params:
            if self.complete:
                answer = self.complete.pop(0)
                if answer.status != 200 or b"<Error>" in answer._body.getvalue():
                    return answer
            listed = re.findall(rb"<PartNumber>(\d+)</PartNumber><ETag>&quot;etag-(\d+)&quot;"
                                rb"|<PartNumber>(\d+)</PartNumber><ETag>\"etag-(\d+)\"", body)
            numbers = [int(a or c) for a, b, c, d in listed]
            assert numbers == sorted(self.parts), numbers
            assert all(int(a or c) == int(b or d) for a, b, c, d in listed)
            self.object = b"".join(self.parts[n] for n in numbers)
            return FakeResponse(200, b"<CompleteMultipartUploadResult/>")
        if method == "DELETE" and "uploadId" in params:
            return self.abort
        raise AssertionError((method, params))

    def count(self, method, key):
        return sum(1 for m, _, q, _ in self.requests if m == method and key in q)


MIB = 1024 * 1024


class StillOpen(io.BufferedIOBase):
    """One framed answer on a connection the store keeps open, which is what
    a store does with a keep-alive connection. An unbounded read of it ends
    only when the store closes, minutes later; a bounded one ends at once."""

    def __init__(self, answer):
        self.answer = io.BytesIO(answer)
        self.unbounded = 0

    def read(self, size=-1):
        if size is None or size < 0:
            self.unbounded += 1
            raise AssertionError("read to the end of the connection: it waits for the close")
        return self.answer.read(size)

    def readline(self, limit=-1):
        return self.answer.readline(limit)

    def readable(self):
        return True


class AnswerWithNoBody(unittest.TestCase):
    """A write is answered `200` with `Content-Length: 0` and an ETag: there
    is no body to read, and reading one anyway waits for the store to hang
    up. It did: every object written cost the store's idle timeout, about
    120 s, whatever wait the client allowed, and `check`, which allows 15 s,
    failed every build."""

    ANSWER = b'HTTP/1.1 200 OK\r\nContent-Length: 0\r\nETag: "d41d8cd9"\r\n\r\n'

    def response(self, answer=None):
        stream = StillOpen(self.ANSWER if answer is None else answer)
        sock = mock.Mock()
        sock.makefile.return_value = stream
        response = http.client.HTTPResponse(sock)
        response.begin()
        return response, stream

    def test_an_empty_body_is_not_read_to_the_end_of_the_connection(self):
        response, stream = self.response()
        self.assertEqual(ci_store._read(response), b"")
        self.assertEqual(stream.unbounded, 0,
                         "an answer framed by its length is read to that length")

    def test_a_body_is_read_to_its_length_and_no_further(self):
        answer = b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nbody"
        response, stream = self.response(answer)
        self.assertEqual(ci_store._read(response), b"body")
        self.assertEqual(stream.unbounded, 0,
                         "an answer framed by its length is read to that length")


class Multipart(unittest.TestCase):
    ENV = dict(SECRET_ENV, TUILE_CI_STORE_PART_BYTES=str(5 * MIB), TUILE_CI_STORE_PARALLEL="3")

    def setUp(self):
        patcher = mock.patch.object(ci_store.time, "sleep", lambda s: None)
        patcher.start()
        self.addCleanup(patcher.stop)
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)
        self.data = os.urandom(12 * MIB + 3)
        self.source = os.path.join(self.dir.name, "archive")
        with open(self.source, "wb") as f:
            f.write(self.data)

    def run_put(self, fake):
        out, err = io.StringIO(), io.StringIO()
        with mock.patch.object(ci_store, "_connect", lambda store: fake.connection()), \
                contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = ci_store.main(["put", self.source, "o/r/1/test-archive.tar.zst"], self.ENV)
        return code, out.getvalue() + err.getvalue()

    def test_a_large_file_goes_up_in_parts_completed_in_order(self):
        fake = FakeS3()
        code, text = self.run_put(fake)
        self.assertEqual(code, 0, text)
        self.assertEqual(fake.object, self.data)
        self.assertEqual(sorted(fake.parts), [1, 2, 3])
        self.assertEqual([len(fake.parts[n]) for n in (1, 2, 3)], [5 * MIB, 5 * MIB, 2 * MIB + 3])
        self.assertEqual((fake.count("POST", "uploads"), fake.count("POST", "uploadId"),
                          fake.count("DELETE", "uploadId")), (1, 1, 0))
        create = next(r for r in fake.requests if r[2] == "uploads")
        self.assertIn("/test-archive/o/r/1/test-archive.tar.zst", create[1])
        self.assertIn(f"{len(self.data)} bytes in", text)
        self.assertIn("3 parts, 0 sent again", text)
        self.assert_no_credential(text)

    def test_a_failed_part_is_sent_again_alone(self):
        fake = FakeS3(fail_part={2: [FakeResponse(503), FakeResponse(500)]})
        code, text = self.run_put(fake)
        self.assertEqual(code, 0, text)
        self.assertEqual(fake.part_sends, {1: 1, 2: 3, 3: 1})
        self.assertEqual(fake.object, self.data)
        self.assertIn("part 2 of 3: HTTP 503", text)
        self.assertIn("3 parts, 2 sent again", text)

    def test_a_part_refused_for_good_aborts_once_and_keeps_the_real_error(self):
        refused = b"<Error><Code>AccessDenied</Code><Message>no</Message></Error>"
        fake = FakeS3(fail_part={2: [FakeResponse(403, refused)]},
                      abort=FakeResponse(403, refused))
        code, text = self.run_put(fake)
        self.assertEqual(code, 1)
        self.assertEqual(fake.count("POST", "uploadId"), 0)
        self.assertEqual(fake.count("DELETE", "uploadId"), 1)
        self.assertEqual(fake.part_sends[2], 1)
        self.assertIn("aborting the unfinished upload failed (HTTP 403 AccessDenied: no)", text)
        last = text.strip().splitlines()[-1]
        self.assertIn("part 2 of 3: HTTP 403 AccessDenied", last)
        self.assert_no_credential(text)

    def test_a_200_with_an_error_body_to_complete_is_a_failure(self):
        error = b"<Error><Code>InternalError</Code><Message>try again</Message></Error>"
        fake = FakeS3(complete=[FakeResponse(200, error) for _ in range(5)])
        code, text = self.run_put(fake)
        self.assertEqual(code, 1)
        self.assertIsNone(fake.object)
        self.assertIn("completing the upload: HTTP 200 InternalError: try again (in a 200 answer)",
                      text)
        self.assertEqual(fake.count("DELETE", "uploadId"), 1)
        self.assertIn("the unfinished upload was aborted", text)

    def test_a_200_with_an_error_body_then_success_completes(self):
        error = b"<Error><Code>InternalError</Code><Message>try again</Message></Error>"
        fake = FakeS3(complete=[FakeResponse(200, error)])
        code, text = self.run_put(fake)
        self.assertEqual(code, 0, text)
        self.assertEqual(fake.object, self.data)

    def test_a_file_of_one_part_keeps_the_single_put(self):
        fake = FakeS3()
        with open(self.source, "wb") as f:
            f.write(b"x" * (5 * MIB))
        conns = []

        def connection(store):
            conn = FakeConnection()
            conns.append(conn)
            return conn
        FakeConnection.responses = [FakeResponse(200)]
        FakeConnection.sent = []
        out = io.StringIO()
        with mock.patch.object(ci_store, "_connect", connection), \
                contextlib.redirect_stdout(out), contextlib.redirect_stderr(out):
            code = ci_store.main(["put", self.source, "k"], self.ENV)
        self.assertEqual(code, 0, out.getvalue())
        self.assertEqual([(m, p) for m, p, *_ in FakeConnection.sent], [("PUT", "/test-archive/k")])
        self.assertIn("1 part, 0 sent again", out.getvalue())
        self.assertEqual(fake.requests, [])

    def assert_no_credential(self, text):
        for leak in ("LEAKYKEYID", "leaky/secret", "Signature=", "AWS4-HMAC-SHA256"):
            self.assertNotIn(leak, text)


class ResumedGet(unittest.TestCase):
    def setUp(self):
        FakeConnection.responses = []
        FakeConnection.sent = []
        for p in (mock.patch.object(ci_store, "_connect", lambda store: FakeConnection()),
                  mock.patch.object(ci_store.time, "sleep", lambda s: None)):
            p.start()
            self.addCleanup(p.stop)
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)
        self.target = os.path.join(self.dir.name, "out")

    def run_get(self):
        out = io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(out):
            code = ci_store.main(["get", "k", self.target], SECRET_ENV)
        return code, out.getvalue()

    def content(self):
        with open(self.target, "rb") as f:
            return f.read()

    def test_a_lost_connection_continues_from_the_bytes_received(self):
        FakeConnection.responses = [
            FakeResponse(200, b"hel", {"Content-Length": "5", "ETag": '"e1"'}),
            FakeResponse(206, b"lo", {"Content-Length": "2", "Content-Range": "bytes 3-4/5"}),
        ]
        code, text = self.run_get()
        self.assertEqual(code, 0, text)
        self.assertEqual(self.content(), b"hello")
        first, second = FakeConnection.sent[0][2], FakeConnection.sent[1][2]
        self.assertNotIn("Range", first)
        self.assertEqual((second["Range"], second["If-Match"]), ("bytes=3-", '"e1"'))
        self.assertIn("resumed 1 time", text)
        self.assertEqual(os.listdir(self.dir.name), ["out"])

    def test_another_range_than_asked_starts_over(self):
        FakeConnection.responses = [
            FakeResponse(200, b"hel", {"Content-Length": "5"}),
            FakeResponse(206, b"hello", {"Content-Length": "5", "Content-Range": "bytes 0-4/5"}),
            FakeResponse(200, b"hello", {"Content-Length": "5"}),
        ]
        code, text = self.run_get()
        self.assertEqual(code, 0, text)
        self.assertEqual(self.content(), b"hello")
        self.assertNotIn("Range", FakeConnection.sent[2][2])

    def test_a_store_that_ignores_the_range_starts_over(self):
        FakeConnection.responses = [
            FakeResponse(200, b"hel", {"Content-Length": "5"}),
            FakeResponse(200, b"hello", {"Content-Length": "5"}),
        ]
        code, text = self.run_get()
        self.assertEqual(code, 0, text)
        self.assertEqual(self.content(), b"hello")

    def test_an_object_changed_since_starts_over(self):
        FakeConnection.responses = [
            FakeResponse(200, b"hel", {"Content-Length": "5", "ETag": '"e1"'}),
            FakeResponse(412, b"<Error><Code>PreconditionFailed</Code></Error>"),
            FakeResponse(200, b"HELLO", {"Content-Length": "5", "ETag": '"e2"'}),
        ]
        code, text = self.run_get()
        self.assertEqual(code, 0, text)
        self.assertEqual(self.content(), b"HELLO")
        self.assertNotIn("Range", FakeConnection.sent[2][2])


class FailFastAndSayWhere(unittest.TestCase):
    """Against real sockets on this machine, and a resolver that is told
    what to answer: the phase is named, every address is tried, and a dead
    path fails in seconds, not minutes."""

    def setUp(self):
        patcher = mock.patch.object(ci_store.time, "sleep", lambda s: None)
        patcher.start()
        self.addCleanup(patcher.stop)

    def env(self, port, **more):
        return dict(SECRET_ENV, TUILE_CI_STORE_ENDPOINT=f"https://127.0.0.1:{port}",
                    TUILE_CI_STORE_CONNECT_TIMEOUT="0.3", **more)

    def run_main(self, argv, env):
        out = io.StringIO()
        started = time.monotonic()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(out):
            code = ci_store.main(argv, env)
        return code, out.getvalue(), time.monotonic() - started

    def test_check_against_a_listener_that_never_answers_fails_in_seconds(self):
        # Listens, never accepts: TCP connects (the kernel's backlog), the
        # TLS handshake never gets an answer.
        listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        self.addCleanup(listener.close)
        listener.bind(("127.0.0.1", 0))
        listener.listen(8)
        port = listener.getsockname()[1]
        code, text, seconds = self.run_main(["check", "o/r/1/check"], self.env(port))
        self.assertEqual(code, 1)
        self.assertLess(seconds, 5)
        self.assertIn("TLS handshake (1 address tried): TimeoutError", text)
        self.assertIn("after 3 attempts", text)
        self.assertEqual(text.count("attempt "), 2)
        self.assertNotIn("127.0.0.1", text)
        self.assertNotIn("leaky", text)

    def test_a_handshake_that_fails_closes_its_socket(self):
        # A TLS socket owns the descriptor of the socket it wraps: closing
        # the plain one after a failed handshake would close nothing.
        listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        self.addCleanup(listener.close)
        listener.bind(("127.0.0.1", 0))
        listener.listen(8)
        made = []
        real_context = ci_store.ssl.create_default_context

        def context_that_keeps_its_sockets():
            context = real_context()
            wrap = context.wrap_socket

            def wrap_and_keep(*args, **kwargs):
                made.append(wrap(*args, **kwargs))
                return made[-1]

            context.wrap_socket = wrap_and_keep
            return context

        with mock.patch.object(ci_store.ssl, "create_default_context",
                               context_that_keeps_its_sockets):
            code, _, _ = self.run_main(["check", "o/r/1/check"],
                                       self.env(listener.getsockname()[1]))
        self.assertEqual(code, 1)
        self.assertEqual(len(made), 3)
        self.assertEqual([tls.fileno() for tls in made], [-1, -1, -1])

    def test_every_address_is_tried(self):
        closed = []
        for _ in range(2):
            sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
            sock.bind(("127.0.0.1", 0))
            closed.append(sock.getsockname())
            sock.close()
        answers = [(socket.AF_INET, socket.SOCK_STREAM, 6, "", address) for address in closed]
        tried = []
        real_socket = socket.socket

        def recording_socket(*args):
            sock = real_socket(*args)
            tried.append(sock)
            return sock

        with mock.patch.object(ci_store.socket, "getaddrinfo", return_value=answers), \
                mock.patch.object(ci_store.socket, "socket", recording_socket):
            code, text, seconds = self.run_main(["check", "k"], self.env(closed[0][1]))
        self.assertEqual(code, 1)
        self.assertIn("connecting (2 addresses tried): ConnectionRefusedError", text)
        self.assertEqual(len(tried), 2 * 3)
        self.assertLess(seconds, 5)

    def test_a_name_that_does_not_resolve_says_so(self):
        error = socket.gaierror(socket.EAI_NONAME, "Name or service not known")
        with mock.patch.object(ci_store.socket, "getaddrinfo", side_effect=error):
            code, text, _ = self.run_main(["get", "k", "out"], self.env(443))
        self.assertEqual(code, 1)
        self.assertIn("resolving: gaierror: Name or service not known", text)

    def test_the_wait_for_an_answer_is_named(self):
        class Silent(FakeConnection):
            def request(self, method, path, body=None, headers=None):
                pass

            def getresponse(self):
                raise TimeoutError("timed out")

        with mock.patch.object(ci_store, "_connect", lambda store: Silent()):
            code, text, _ = self.run_main(["check", "k"], dict(SECRET_ENV))
        self.assertEqual(code, 1)
        self.assertIn("waiting for the answer: TimeoutError", text)

    def test_a_read_that_stops_is_named(self):
        class Broken(FakeResponse):
            def read(self, n=-1):
                raise ConnectionResetError(104, "Connection reset by peer")

        FakeConnection.responses = [Broken(200, b"", {"Content-Length": "5"})
                                    for _ in range(5)]
        with mock.patch.object(ci_store, "_connect", lambda store: FakeConnection()):
            code, text, _ = self.run_main(["get", "k", os.path.join(tempfile.gettempdir(),
                                                                    "ci-store-never")],
                                          dict(SECRET_ENV))
        self.assertEqual(code, 1)
        self.assertIn("reading the answer: ConnectionResetError: Connection reset by peer", text)

if __name__ == "__main__":
    unittest.main()
