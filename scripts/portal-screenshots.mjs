#!/usr/bin/env node
// Capture the portal demo gallery with headless Chrome + CDP.
//
//   node scripts/portal-screenshots.mjs
//
// Defaults target the demo stack at https://portal.cookie433.messwithdns.com.
// Override with env vars:
//   PORTAL_BASE, CHROME, SHOT_DIR, GALLERY_DIR
//   GATEWAY, PRODUCT, CONSUMER
//   PUBLISHER_USER/PUBLISHER_PASSWORD, CONSUMER_USER/CONSUMER_PASSWORD,
//   ADMIN_USER/ADMIN_PASSWORD (passwords default to the usernames)
//
// Requires Chrome/Chromium and, for the committed WebP gallery, ImageMagick.
// Demo data comes from scripts/kind-deploy.sh, keycloak-demo.sh and bff-demo.sh:
// gateway `public`, product `greetings`, consumer `bob-greetings`, and users
// alice (publisher), bob (consumer), carol (admin).

import { spawn, spawnSync } from "node:child_process";
import { mkdir, writeFile } from "node:fs/promises";
import { setTimeout as sleep } from "node:timers/promises";

const BASE = process.env.PORTAL_BASE || "https://portal.cookie433.messwithdns.com";
const OUT = process.env.SHOT_DIR || "artifact/screenshots";
const GALLERY = process.env.GALLERY_DIR || "docs/images/portal";
const PORT = 9222;
const WIDTH = 1600;
const HEIGHT = 1000;
const SCALE = 2;

const GATEWAY = process.env.GATEWAY || "public";
const PRODUCT = process.env.PRODUCT || "greetings";
const CONSUMER = process.env.CONSUMER || "bob-greetings";

function credentials(role, fallback) {
  const upper = role.toUpperCase();
  const user = process.env[`${upper}_USER`] || fallback;
  return { user, password: process.env[`${upper}_PASSWORD`] || user };
}

const users = {
  publisher: credentials("PUBLISHER", "alice"),
  consumer: credentials("CONSUMER", "bob"),
  admin: credentials("ADMIN", "carol"),
};

class CDP {
  constructor(url) {
    this.url = url;
    this.id = 0;
    this.pending = new Map();
  }

  async open() {
    this.ws = new WebSocket(this.url);
    await new Promise((resolve, reject) => {
      this.ws.onopen = resolve;
      this.ws.onerror = reject;
    });
    this.ws.onmessage = (event) => {
      const message = JSON.parse(event.data);
      if (message.id && this.pending.has(message.id)) {
        const { resolve, reject } = this.pending.get(message.id);
        this.pending.delete(message.id);
        if (message.error) reject(new Error(message.error.message));
        else resolve(message.result);
      }
    };
  }

  send(method, params = {}) {
    const id = ++this.id;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.ws.send(JSON.stringify({ id, method, params }));
    });
  }

  async eval(expression) {
    const result = await this.send("Runtime.evaluate", {
      expression,
      returnByValue: true,
      awaitPromise: true,
    });
    if (result.exceptionDetails) {
      throw new Error(result.exceptionDetails.text || "evaluate failed");
    }
    return result.result.value;
  }
}

async function poll(label, fn, timeout = 30000, interval = 250) {
  const start = Date.now();
  let last;
  while (Date.now() - start < timeout) {
    try {
      last = await fn();
      if (last) return last;
    } catch (error) {
      last = error.message;
    }
    await sleep(interval);
  }
  throw new Error(`timeout waiting for ${label} (last: ${JSON.stringify(last)})`);
}

async function newTarget() {
  const response = await fetch(`http://127.0.0.1:${PORT}/json/new?about:blank`, {
    method: "PUT",
  });
  if (!response.ok) throw new Error(`cannot create target: ${response.status}`);
  return response.json();
}

async function shoot(cdp, file) {
  await cdp.send("Emulation.setEmulatedMedia", {
    features: [{ name: "prefers-color-scheme", value: "dark" }],
  });
  const { data } = await cdp.send("Page.captureScreenshot", { format: "png" });
  await writeFile(`${OUT}/${file}`, Buffer.from(data, "base64"));
  console.log(`saved ${OUT}/${file}`);
}

async function login(cdp, flow, { user, password }) {
  await cdp.send("Network.clearBrowserCookies");
  await cdp.send("Page.navigate", { url: `${BASE}/auth/${flow}/login` });

  // Either the Keycloak form appears, or the BFF already has a session.
  const state = await poll(
    "login state",
    async () => {
      if (await cdp.eval("!!document.querySelector('#username')")) return "form";
      const href = await cdp.eval("location.href");
      const shell = await cdp.eval(
        "document.body ? document.body.innerText.length > 200 : false",
      );
      return shell && !href.includes("/iam/") ? "session" : false;
    },
    45000,
  );

  if (state === "form") {
    const creds = JSON.stringify({ user, password });
    await cdp.eval(`(() => {
      const { user, password } = ${creds};
      const set = (selector, value) => {
        const el = document.querySelector(selector);
        const setter = Object.getOwnPropertyDescriptor(
          Object.getPrototypeOf(el), "value").set;
        setter.call(el, value);
        el.dispatchEvent(new Event("input", { bubbles: true }));
      };
      set("#username", user);
      set("#password", password);
      document.querySelector("#kc-login").click();
    })()`);

    await poll(
      "return to portal",
      async () => {
        const href = await cdp.eval("location.href");
        const body = await cdp.eval("document.body ? document.body.innerText : ''");
        if (/invalid username or password/i.test(body)) {
          throw new Error(`login rejected for ${user}`);
        }
        return href.startsWith(BASE) && !href.includes("/iam/");
      },
      45000,
    );
  }

  await poll("portal shell", () => cdp.eval("document.body.innerText.length > 200"));
  await cdp.eval("localStorage.setItem('pingoway.theme','dark')");
}

async function session({ flow, credentials, shots }) {
  const target = await newTarget();
  const cdp = new CDP(target.webSocketDebuggerUrl);
  await cdp.open();
  await cdp.send("Page.enable");
  await cdp.send("Runtime.enable");
  await cdp.send("Network.enable");
  await cdp.send("Emulation.setDeviceMetricsOverride", {
    width: WIDTH,
    height: HEIGHT,
    deviceScaleFactor: SCALE,
    mobile: false,
  });

  try {
    await login(cdp, flow, credentials);
    for (const { path, marker, file, prepare } of shots) {
      await cdp.send("Page.navigate", { url: BASE + path });
      if (prepare) {
        await sleep(900);
        await cdp.eval(prepare);
      }
      await poll(
        `${file} content`,
        () =>
          cdp.eval(
            `document.body.innerText.toLowerCase().includes(${JSON.stringify(marker.toLowerCase())})`,
          ),
        40000,
      );
      await sleep(1500);
      await shoot(cdp, file);
    }
  } finally {
    try {
      await cdp.send("Page.close");
    } catch {}
    cdp.ws.close();
  }
}

function webp() {
  if (spawnSync("magick", ["-version"], { stdio: "ignore" }).status !== 0) {
    console.warn(`ImageMagick not found; PNGs are in ${OUT}`);
    return;
  }
  spawnSync("mkdir", ["-p", GALLERY], { stdio: "inherit" });
  for (const file of captured) {
    const source = `${OUT}/${file}`;
    const target = `${GALLERY}/${file.replace(/\.png$/, ".webp")}`;
    const result = spawnSync(
      "magick",
      [source, "-resize", "1600x1000", "-strip", "-quality", "85", target],
      { stdio: "inherit" },
    );
    if (result.status !== 0) {
      throw new Error(`cannot convert ${source} to ${target}`);
    }
    console.log(`saved ${target}`);
  }
}

const captured = [];

const chrome = spawn(
  process.env.CHROME || "/usr/bin/google-chrome-stable",
  [
    "--headless=new",
    `--remote-debugging-port=${PORT}`,
    `--user-data-dir=/tmp/opencode/chrome-shots-${process.pid}`,
    "--ignore-certificate-errors",
    "--disable-gpu",
    "--hide-scrollbars",
    "--no-first-run",
    "--no-default-browser-check",
    `--window-size=${WIDTH},${HEIGHT}`,
    "about:blank",
  ],
  { stdio: "ignore" },
);

try {
  await mkdir(OUT, { recursive: true });
  await poll(
    "chrome devtools",
    async () => (await fetch(`http://127.0.0.1:${PORT}/json/version`)).ok,
    20000,
  );

  await session({
    flow: "publisher",
    credentials: users.publisher,
    shots: [
      { path: `/?gateway=${GATEWAY}&tab=routes`, marker: GATEWAY, file: "publisher-routes.png" },
      { path: `/?gateway=${GATEWAY}&tab=upstreams`, marker: "Test upstream", file: "publisher-upstreams.png" },
      { path: `/?gateway=${GATEWAY}&tab=policies`, marker: "Policies", file: "publisher-policies.png" },
      { path: `/?gateway=${GATEWAY}&tab=consumers`, marker: CONSUMER, file: "publisher-consumers.png" },
      { path: `/?gateway=${GATEWAY}&tab=catalog`, marker: PRODUCT, file: "publisher-catalog.png" },
      {
        path: `/?gateway=${GATEWAY}&tab=subscriptions`,
        marker: CONSUMER,
        file: "publisher-subscriptions.png",
        prepare: `(() => {
          const select = [...document.querySelectorAll("select")].find((el) =>
            [...el.options].some((option) => option.value === "pending"));
          if (!select) return false;
          select.value = "all";
          select.dispatchEvent(new Event("change", { bubbles: true }));
          return true;
        })()`,
      },
    ],
  });
  captured.push(
    "publisher-routes.png",
    "publisher-upstreams.png",
    "publisher-policies.png",
    "publisher-consumers.png",
    "publisher-catalog.png",
    "publisher-subscriptions.png",
  );

  await session({
    flow: "consumer",
    credentials: users.consumer,
    shots: [
      { path: "/developer", marker: "Credentials", file: "developer-console.png" },
      {
        path: `/developer?view=catalog&consumer=${CONSUMER}`,
        marker: PRODUCT,
        file: "developer-catalog.png",
      },
      {
        path: `/developer?view=subscriptions&consumer=${CONSUMER}`,
        marker: PRODUCT,
        file: "developer-subscriptions.png",
      },
    ],
  });
  captured.push(
    "developer-console.png",
    "developer-catalog.png",
    "developer-subscriptions.png",
  );

  await session({
    flow: "publisher",
    credentials: users.admin,
    shots: [{ path: "/admin", marker: "Users", file: "admin-console.png" }],
  });
  captured.push("admin-console.png");

  webp();
} finally {
  chrome.kill("SIGTERM");
}
