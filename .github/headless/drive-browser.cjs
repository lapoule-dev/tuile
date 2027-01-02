// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright lapoule.dev
//
// Opens the page wasm-bindgen-test-runner serves (NO_HEADLESS=1) in headless
// Chromium and waits for its verdict: for a runner with no browser installed
// and no WebDriver to match, Chromium and its driver both come from npm.
//
// CHROME_PATH names a browser the runner has instead: a GitHub-hosted
// runner's Chrome, whose headless mode has WebGPU, which the npm build's
// headless shell has not. It is launched with the page's flags alone.
//
// The browser is required where it is used, not here: `verdict` below is
// read by a test of its own (drive-browser.test.cjs), which drives it with a
// page of its own making and has no browser to install.

// How long the page may say NOTHING before it is called stuck. It is not a
// budget for the suite: a suite that keeps saying something keeps going,
// however long it takes. What it bounds is silence — a page whose harness
// died, whose worker never started, whose device never came — and the
// longest a single one of these tests is silent for, start to finish, is
// about forty-five seconds on the slowest runner seen.
const QUIET_MS = 120000;
// How often the page's text is read while it says nothing.
const POLL_MS = 500;

// What the runner writes when every test of the module has run.
const VERDICT = /test result: (ok|FAILED)/;

const pause = (ms) => new Promise((done) => setTimeout(done, ms));

// Waits for `page` to reach its verdict, and says what it found: the page's
// text, and how long the page had been silent when the wait gave up (0 when
// a verdict arrived).
//
// `heard.at` is when the page last said anything — the caller stirs it on
// every console message, this stirs it whenever the page's text grows — so
// the wait ends on a page that has STOPPED, never on one that is merely
// slow. A fixed wall on the whole suite, which is what this used to be,
// reads a loaded machine as a failed test: three software-rendered films
// take about 90 s on an idle runner and about 125 s on a busy one, so the
// wall struck mid-suite, with two tests green and the third a few seconds
// from its end, and the driver reported a bare exit 1 that no log told
// apart from an assertion.
async function verdict(page, heard, options = {}) {
  const { quiet = QUIET_MS, poll = POLL_MS, now = Date.now, sleep = pause } = options;
  let said = null;
  for (;;) {
    const text = await page.evaluate(() => document.body.textContent);
    if (VERDICT.test(text)) {
      return { text, silent: 0 };
    }
    if (text !== said) {
      said = text;
      heard.at = now();
    }
    const silent = now() - heard.at;
    if (silent >= quiet) {
      return { text, silent };
    }
    await sleep(Math.min(poll, quiet - silent));
  }
}

async function drive() {
  const puppeteer = require("puppeteer-core");
  const installed = process.env.CHROME_PATH;
  const chromium = installed
    ? { args: [], executablePath: async () => installed }
    : require("@sparticuz/chromium");
  // The page's own flags beside Chromium's, space-separated: a GPU drawn in
  // software, for a page that asks WebGPU for an adapter. A flag given here
  // replaces Chromium's of the same name — Chromium reads one value of a
  // switch, the last — except the feature lists, which are joined.
  const extra = (process.env.CHROMIUM_FLAGS || "").split(" ").filter((f) => f);
  const name = (flag) => flag.split("=")[0];
  const lists = new Set(["--enable-features", "--disable-features"]);
  const joined = new Map();
  const given = new Map();
  for (const flag of extra) {
    if (lists.has(name(flag))) {
      joined.set(name(flag), [...(joined.get(name(flag)) || []), flag.slice(name(flag).length + 1)]);
    } else {
      given.set(name(flag), flag);
    }
  }
  if (extra.length) {
    // A GPU is asked for: none of Chromium's flags that turn it off.
    given.set("--disable-gpu", null);
    given.set("--single-process", null);
  }
  const args = [];
  for (const flag of chromium.args) {
    if (lists.has(name(flag))) {
      joined.set(name(flag), [flag.slice(name(flag).length + 1), ...(joined.get(name(flag)) || [])]);
    } else if (!given.has(name(flag))) {
      args.push(flag);
    }
  }
  for (const flag of given.values()) {
    if (flag) args.push(flag);
  }
  for (const [list, values] of joined) {
    args.push(`${list}=${values.join(",").split(",").filter((v) => v).join(",")}`);
  }
  console.log(`flags: ${args.join(" ")}`);
  const browser = await puppeteer.launch({
    args,
    executablePath: await chromium.executablePath(),
    headless: true,
    // The browser's own stderr, for a page whose GPU is in question.
    dumpio: process.env.TUILE_BROWSER_LOG === "1",
  });
  const page = await browser.newPage();
  // When the page last said anything, console and text alike.
  const heard = { at: Date.now() };
  page.on("console", (message) => {
    heard.at = Date.now();
    console.log(`console: ${message.text()}`);
  });
  page.on("pageerror", (error) => {
    heard.at = Date.now();
    console.log(`page error: ${error}`);
  });
  await page.goto(process.argv[2]);
  console.log(`user agent: ${await browser.userAgent()}`);
  heard.at = Date.now();
  // The runner's output element may be hidden: read its text, not what shows.
  const { text, silent } = await verdict(page, heard);
  console.log(text);
  if (silent) {
    console.error(
      `the page said nothing for ${Math.round(silent / 1000)}s and never reached a verdict: ` +
        "it is stuck, not slow — the text above is as far as it got",
    );
  }
  const ok = VERDICT.test(text) && /test result: ok/.test(text);
  if (!ok && extra.length) {
    // What the browser says of its GPU, for a page that found none.
    const gpu = await browser.newPage();
    await gpu.goto("chrome://gpu").catch(() => {});
    await pause(3000);
    const said = await gpu.evaluate(() => document.body.innerText).catch((e) => `${e}`);
    console.log(`chrome://gpu:\n${said}`);
  }
  await browser.close();
  process.exit(ok ? 0 : 1);
}

module.exports = { verdict, QUIET_MS, POLL_MS };

if (require.main === module) {
  drive().catch((error) => {
    console.error(error);
    process.exit(1);
  });
}
