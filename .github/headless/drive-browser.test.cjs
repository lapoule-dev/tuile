// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright lapoule.dev
//
// What drive-browser.cjs waits for: a page that keeps saying something is
// waited for however long it takes, and a page that has stopped saying
// anything is called stuck. The windows here are milliseconds, not the two
// minutes of the real thing; the page is a stand-in, so no browser is
// installed and nothing is rendered.
//
//   node --test .github/headless/drive-browser.test.cjs
const test = require("node:test");
const assert = require("node:assert");
const { verdict } = require("./drive-browser.cjs");

// A stand-in for puppeteer's page: `evaluate` gives whatever `lines` say
// by now. Every entry is [after how many milliseconds, the page's text].
function page(lines) {
  const begun = Date.now();
  return {
    evaluate() {
      const since = Date.now() - begun;
      let text = "";
      for (const [at, said] of lines) {
        if (since >= at) text = said;
      }
      return Promise.resolve(text);
    },
  };
}

const QUIET = 200;
const options = { quiet: QUIET, poll: 10 };

test("a page that keeps saying something is waited for past the quiet window", async () => {
  // Six hundred milliseconds of a suite whose every word is three quiet
  // windows apart from the next — the wall a suite used to be measured by
  // would have struck at two hundred, with the page running and well.
  const said = page([
    [0, "running 3 tests"],
    [150, "running 3 tests\ntest one ... ok"],
    [300, "running 3 tests\ntest one ... ok\ntest two ... ok"],
    [450, "running 3 tests\ntest one ... ok\ntest two ... ok\ntest three ... ok"],
    [600, "running 3 tests\ntest one ... ok\ntest two ... ok\ntest three ... ok\ntest result: ok. 3 passed"],
  ]);
  const begun = Date.now();
  const { text, silent } = await verdict(said, { at: Date.now() }, options);
  assert.strictEqual(silent, 0, "a verdict arrived, so no silence to report");
  assert.match(text, /test result: ok/);
  assert.ok(Date.now() - begun >= 600, "it waited for the whole suite");
});

test("a page that has stopped saying anything is called stuck", async () => {
  const said = page([[0, "running 3 tests\ntest one ... ok"]]);
  const { text, silent } = await verdict(said, { at: Date.now() }, options);
  assert.ok(silent >= QUIET, `silent for ${silent}ms, the window being ${QUIET}ms`);
  assert.doesNotMatch(text, /test result/, "no verdict, and said so");
  assert.match(text, /test one \.\.\. ok/, "the text it got as far as");
});

test("a page that speaks only on the console is waited for", async () => {
  // The suite's text does not grow while one long test runs; the runner's
  // own `Invoking test` lines do arrive, and the driver stirs `heard` on
  // each. Nothing but that keeps this page alive.
  const said = page([
    [0, "running 1 test"],
    [600, "running 1 test\ntest one ... ok\ntest result: ok. 1 passed"],
  ]);
  const heard = { at: Date.now() };
  const console_ = setInterval(() => {
    heard.at = Date.now();
  }, 50);
  try {
    const { silent } = await verdict(said, heard, options);
    assert.strictEqual(silent, 0, "the console kept it waiting");
  } finally {
    clearInterval(console_);
  }
});

test("a suite that failed is a verdict, not a silence", async () => {
  const said = page([[0, "running 1 test\ntest one ... FAILED\ntest result: FAILED. 0 passed; 1 failed"]]);
  const { text, silent } = await verdict(said, { at: Date.now() }, options);
  assert.strictEqual(silent, 0, "it did not wait out the window on a red suite");
  assert.match(text, /test result: FAILED/);
});
