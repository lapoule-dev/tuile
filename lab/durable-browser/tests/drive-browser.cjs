// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright lapoule.dev
//
// Opens the page wasm-bindgen-test-runner serves (NO_HEADLESS=1) in headless
// Chromium and waits for its verdict: for a runner with no browser installed
// and no WebDriver to match, Chromium and its driver both come from npm.
const chromium = require("@sparticuz/chromium");
const puppeteer = require("puppeteer-core");

(async () => {
  const browser = await puppeteer.launch({
    args: chromium.args,
    executablePath: await chromium.executablePath(),
    headless: true,
  });
  const page = await browser.newPage();
  page.on("console", (message) => console.log(`console: ${message.text()}`));
  page.on("pageerror", (error) => console.log(`page error: ${error}`));
  await page.goto(process.argv[2]);
  console.log(`user agent: ${await browser.userAgent()}`);
  await page.waitForFunction(() => /test result: (ok|FAILED)/.test(document.body.innerText), {
    timeout: 120000,
  });
  const text = await page.evaluate(() => document.body.innerText);
  console.log(text);
  await browser.close();
  process.exit(/test result: ok/.test(text) ? 0 : 1);
})().catch((error) => {
  console.error(error);
  process.exit(1);
});
