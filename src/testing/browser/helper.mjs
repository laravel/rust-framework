// Drives Playwright for Laravel Omega's browser tests, through Playwright's
// public API. Each line on stdin is a request, `{ id, op, ...arguments }`, and
// each reply on stdout is `{ id, value }` or `{ id, error: { message, unavailable } }`.
// Requests run concurrently, since tests run in parallel. The helper exits when
// stdin closes, so a test binary that exits or is killed leaves no browsers behind.
//
// Run as `serve <launch JSON> <pid>`, it instead launches a browser server for
// the test processes of a nextest run to share, prints its endpoint as a reply,
// and exits once process `pid`, the run, does.

import { createRequire } from "node:module";
import { join } from "node:path";
import { createInterface } from "node:readline";

// The first release with `locator.filter({ visible })`.
const MINIMUM_VERSION = [1, 51];

const playwrights = new Map();
const browsers = new Map();
const pages = new Map();
let nextPage = 1;

class Failure extends Error {
    // `missing`: no element matched, as opposed to several.
    constructor(message, { unavailable = false, missing = false } = {}) {
        super(message);
        this.unavailable = unavailable;
        this.missing = missing;
    }
}

// The app's own Playwright, as its `package.json` pins it.
function playwright(basePath) {
    if (playwrights.has(basePath)) {
        return playwrights.get(basePath);
    }

    const require = createRequire(join(basePath, "package.json"));
    for (const name of ["@playwright/test", "playwright", "playwright-core"]) {
        let module;
        try {
            module = require(name);
        } catch (error) {
            if (error.code === "MODULE_NOT_FOUND") {
                continue;
            }
            throw error;
        }

        const version = require(`${name}/package.json`).version;
        const [major, minor] = version.split(".").map(Number);
        if (major < MINIMUM_VERSION[0] || (major === MINIMUM_VERSION[0] && minor < MINIMUM_VERSION[1])) {
            throw new Failure(
                `Browser tests need Playwright ${MINIMUM_VERSION.join(".")} or later, but ${basePath} has ${version}: run \`npm install --save-dev @playwright/test@latest\`.`,
            );
        }

        playwrights.set(basePath, module);
        return module;
    }

    throw new Failure(
        `Playwright isn't installed in ${basePath}: run \`npm install --save-dev @playwright/test\`, then \`npx playwright install chromium\`.`,
        { unavailable: true },
    );
}

// Why a browser couldn't start, or connect.
function launchFailure(engine, error) {
    if (error.message.includes("Executable doesn't exist")) {
        return new Failure(`Playwright's ${engine} isn't installed: run \`npx playwright install ${engine}\`.`, {
            unavailable: true,
        });
    }
    return error;
}

// The browser, launched for this process, or shared through `endpoint`.
function browser({ basePath, engine, headless, endpoint }) {
    const key = JSON.stringify([basePath, engine, headless, endpoint]);
    if (!browsers.has(key)) {
        const type = playwright(basePath)[engine];
        const launching = (endpoint ? type.connect(endpoint) : type.launch({ headless })).catch((error) => {
            browsers.delete(key);
            throw launchFailure(engine, error);
        });
        browsers.set(key, launching);
    }
    return browsers.get(key);
}

// A browser context's options, from a page's.
function contextOptions(basePath, { device, viewport, colorScheme, locale, timezoneId, userAgent }) {
    let options = {};
    if (device === "mobile") {
        options = { viewport: { width: 375, height: 812 }, deviceScaleFactor: 2, isMobile: true, hasTouch: true };
    } else if (device === "desktop") {
        options = { viewport: { width: 1728, height: 1117 }, deviceScaleFactor: 2 };
    } else if (device) {
        const descriptor = playwright(basePath).devices[device];
        if (!descriptor) {
            throw new Failure(
                `Playwright doesn't know the device ${JSON.stringify(device)}: use one of its names, such as "iPhone 15", "Pixel 7" or "iPad Pro 11".`,
            );
        }
        const { defaultBrowserType, ...rest } = descriptor;
        options = rest;
    }

    for (const [name, value] of Object.entries({ viewport, colorScheme, locale, timezoneId, userAgent })) {
        if (value !== undefined && value !== null) {
            options[name] = value;
        }
    }
    return options;
}

// An open page, with the JavaScript errors it had since they were last read.
function entry(id) {
    const entry = pages.get(id);
    if (!entry) {
        throw new Failure("The page was already closed.");
    }
    return entry;
}

// Lines the browser logs as errors that aren't the page's: a failed request
// is the application's answer, which it reports itself, or one the test
// blocked, and `/favicon.ico`'s 404 is in every app without one.
function noise(text) {
    return text.startsWith("Failed to load resource:");
}

// Where in the page's scripts something happened, relative to its origin.
function where(url, line, origin) {
    if (!url) {
        return "";
    }
    const file = url.startsWith(origin) ? url.slice(origin.length) : url;
    return ` (${file}${line ? `:${line}` : ""})`;
}

// How many of a page's console lines a failure shows.
const CONSOLE_LINES = 10;

// Keep a page's uncaught exceptions and `console.error` lines, and its
// recent console lines of any kind. A window is shared by its tabs.
function track(page, window, baseURL) {
    const entry = { page, window, errors: [], console: [] };
    const origin = new URL(baseURL).origin;
    const remember = (line) => {
        entry.console.push(line);
        entry.console.splice(0, entry.console.length - CONSOLE_LINES);
    };
    page.on("pageerror", (error) => {
        const frame = error.stack?.split("\n").find((line) => line.trim().startsWith("at "));
        const line = `Uncaught ${error.name}: ${error.message}${frame ? ` ${frame.trim().replace(origin, "")}` : ""}`;
        entry.errors.push(line);
        remember(line);
    });
    page.on("console", (message) => {
        if (noise(message.text())) {
            return;
        }
        const { url, lineNumber } = message.location();
        const line = `console.${message.type()}: ${message.text()}${where(url, lineNumber + 1, origin)}`;
        if (message.type() === "error") {
            entry.errors.push(line);
        }
        remember(line);
    });
    window.tabs.add(entry);
    const id = nextPage++;
    pages.set(id, entry);
    return id;
}

// Served from this machine, as the app and Vite are.
function local(url) {
    return ["localhost", "127.0.0.1", "[::1]"].includes(url.hostname) || url.hostname.endsWith(".localhost");
}

// Pest's test for a string meant as CSS.
function isCss(selector) {
    if (["#", ".", "[", "internal:"].some((prefix) => selector.startsWith(prefix))) {
        return true;
    }
    if (selector.endsWith("[]")) {
        return false;
    }
    if ([..."[]#>+~:*|^,=()"].some((character) => selector.includes(character))) {
        return true;
    }
    return /\.[a-zA-Z_-][a-zA-Z0-9_-]*/.test(selector);
}

function attribute(name, value) {
    return `[${name}=${JSON.stringify(value)}]`;
}

const quoted = JSON.stringify;

// The ways to find an element, in order: the first that matches wins. A
// guessed name is looked for as the purpose suggests: a button to press, a
// field to fill, and so on. Only visible elements count, before `has` and
// `nth` narrow them, except file inputs, which are often hidden for style.
function strategies(root, target, purpose) {
    const ways = explicit(root, target) ?? guessed(root, target.guess, purpose);
    return ways.map(([description, locator]) => {
        if (purpose !== "file") {
            locator = locator.filter({ visible: true });
        }
        for (const has of target.has ?? []) {
            // Built from the page, as Playwright requires, and matched inside each element.
            const inner = strategies(typeof root.page === "function" ? root.page() : root, has, "content");
            locator = locator.filter({ has: inner.map(([, locator]) => locator).reduce((all, locator) => all.or(locator)) });
            description += ` containing ${inner[0][0]}`;
        }
        if (target.nth !== undefined) {
            locator = locator.nth(target.nth);
            description = `match ${target.nth} of ${description}`;
        }
        return [description, locator];
    });
}

function explicit(root, target) {
    if (target.css !== undefined) {
        return [[`the CSS selector ${quoted(target.css)}`, root.locator(target.css)]];
    }
    if (target.text !== undefined) {
        return [[`the text ${quoted(target.text)}`, root.getByText(target.text, { exact: true }), root.getByText(target.text)]];
    }
    if (target.role !== undefined) {
        return [
            [
                `the ${target.role} named ${quoted(target.name)}`,
                root.getByRole(target.role, { name: target.name, exact: true }),
                root.getByRole(target.role, { name: target.name }),
            ],
        ];
    }
    if (target.label !== undefined) {
        return [[`the field labelled ${quoted(target.label)}`, root.getByLabel(target.label, { exact: true }), root.getByLabel(target.label)]];
    }
    if (target.testId !== undefined) {
        const id = target.testId;
        return [[`the test id ${quoted(id)}`, root.locator(`${attribute("data-testid", id)}, ${attribute("data-test", id)}`)]];
    }
    return undefined;
}

function guessed(root, name, purpose) {
    if (readAsCss(name)) {
        return [[`the CSS selector ${quoted(name)}`, root.locator(name)]];
    }
    if (name.startsWith("@")) {
        return explicit(root, { testId: name.slice(1) });
    }

    const byAttributes = [
        [`the id ${quoted(name)}`, root.locator(attribute("id", name))],
        [`the name ${quoted(name)}`, root.locator(attribute("name", name))],
    ];
    const byText = [`the text ${quoted(name)}`, root.getByText(name, { exact: true }), root.getByText(name)];
    switch (purpose) {
        case "field":
        case "file":
            return [
                [`the field labelled ${quoted(name)}`, root.getByLabel(name, { exact: true }), root.getByLabel(name)],
                ...byAttributes,
                [`the placeholder ${quoted(name)}`, root.getByPlaceholder(name, { exact: true }), root.getByPlaceholder(name)],
            ];
        case "press":
            return [
                [`a button named ${quoted(name)}`, root.getByRole("button", { name, exact: true }), root.getByRole("button", { name })],
                ...byAttributes.map(([description, locator]) => [
                    description.replace("the ", "the button with the "),
                    locator.and(root.getByRole("button")),
                ]),
            ];
        case "click":
            return [
                [
                    `a button or link named ${quoted(name)}`,
                    root.getByRole("button", { name, exact: true }).or(root.getByRole("link", { name, exact: true })),
                    root.getByRole("button", { name }).or(root.getByRole("link", { name })),
                ],
                byText,
                ...byAttributes,
            ];
        case "scope":
            return byAttributes;
        default:
            return [byText, ...byAttributes];
    }
}

// A short description of an element, to tell matches apart.
async function describe(locator) {
    return locator.evaluate((element) => {
        const text = (element.innerText ?? element.textContent ?? "").trim().replace(/\s+/g, " ").slice(0, 40);
        const attributes = ["id", "name", "type", "href", "class"]
            .filter((name) => element.hasAttribute(name))
            .map((name) => ` ${name}="${element.getAttribute(name).slice(0, 40)}"`)
            .join("");
        return `<${element.tagName.toLowerCase()}${attributes}>${text}`;
    });
}

// For a name read as CSS, how to find it by its text instead.
function hint(target) {
    if (target.guess !== undefined && readAsCss(target.guess)) {
        return `. The name was read as CSS: use \`text(${quoted(target.guess)})\` to find it by its text`;
    }
    return (target.has ?? []).map(hint).find(Boolean) ?? "";
}

const sleep = (milliseconds) => new Promise((resolve) => setTimeout(resolve, milliseconds));

// Names that read as CSS but that Playwright rejects as CSS, such as
// "Body (min 10 characters)", by whether they're valid. Such a name is far
// more likely a label or text than a broken selector, so it's looked up as one.
const cssValidity = new Map();

function readAsCss(name) {
    return isCss(name) && cssValidity.get(name) !== false;
}

function invalidCss(error) {
    return error.message.includes("is not a valid selector") || error.message.includes("Unexpected token");
}

// Check each name of a request's targets and scopes that reads as CSS, once.
async function checkCss(page, { target, scope = [] }) {
    const targets = [target, ...scope];
    while (targets.length > 0) {
        const next = targets.pop();
        if (next === undefined) {
            continue;
        }
        targets.push(...(next.has ?? []));
        const name = next.guess;
        if (name === undefined || !isCss(name) || cssValidity.has(name)) {
            continue;
        }
        try {
            await page.locator(name).count();
            cssValidity.set(name, true);
        } catch (error) {
            if (!invalidCss(error)) {
                throw error;
            }
            cssValidity.set(name, false);
        }
    }
}

// Count a locator's elements, explaining a selector that isn't valid CSS.
async function count(locator, description, target) {
    try {
        return await locator.count();
    } catch (error) {
        if (invalidCss(error)) {
            throw new Failure(`${description} isn't valid CSS${hint(target)}.`);
        }
        throw error;
    }
}

// The one element the target means, waiting for it to appear.
async function find(root, target, purpose, timeout, ways = strategies(root, target, purpose)) {
    const deadline = Date.now() + timeout;
    for (;;) {
        for (const [description, candidates] of ways) {
            const matches = await count(candidates, description, target);
            if (matches === 1) {
                return candidates;
            }
            if (matches > 1) {
                const shown = await Promise.all([...Array(Math.min(matches, 5)).keys()].map((n) => describe(candidates.nth(n))));
                throw new Failure(
                    `${matches} elements match ${description}, so it's unclear which one to use:\n${shown.map((match) => `    ${match}`).join("\n")}\n  Use a more specific name, or \`within\`.`,
                );
            }
        }

        if (Date.now() >= deadline) {
            const near = await nearMatches(root, target, purpose).catch(() => []);
            const listed = near.length > 0 ? `\n  These contain the name, but don't match it exactly:\n${near.map((match) => `    ${match}`).join("\n")}` : "";
            throw new Failure(`No visible element matches ${ways.map(([description]) => description).join(", or ")}${hint(target)}.${listed}`, {
                missing: true,
            });
        }
        await sleep(50);
    }
}

// Visible elements whose name contains one a target looks for exactly,
// such as a heading with a badge, which its exact name misses. Names
// inside \`has\` count too, since they're often the part that's off.
async function nearMatches(root, target, purpose) {
    const ways = explicit(root, target) ?? (target.guess === undefined ? [] : guessed(root, target.guess, purpose));
    const near = [];
    for (const [, , loose] of ways) {
        if (loose !== undefined) {
            const matches = loose.filter({ visible: true });
            const shown = Math.min(await matches.count(), 3);
            for (let n = 0; n < shown; n++) {
                near.push(await describe(matches.nth(n)));
            }
        }
    }
    const page = typeof root.page === "function" ? root.page() : root;
    for (const has of target.has ?? []) {
        near.push(...(await nearMatches(page, has, "content")));
    }
    return [...new Set(near)].slice(0, 3);
}

// How many visible elements the target means, by the first way that finds any.
async function visible(root, target) {
    for (const [description, locator] of strategies(root, target, "content")) {
        const matches = await count(locator, description, target);
        if (matches > 0) {
            return matches;
        }
    }
    return 0;
}

// How long a request has left of its timeout, which its scopes, its element
// and the action share. Never 0, which Playwright reads as no timeout.
function left({ deadline }) {
    return Math.max(1, deadline - Date.now());
}

// What steps are scoped to, by `within`: the page, or the one element each
// scope finds inside the last, waiting for them for up to `timeout`.
async function root(request, timeout = left(request)) {
    let root = entry(request.page).page;
    for (const target of request.scope ?? []) {
        root = await find(root, target, "scope", timeout === 0 ? 0 : left(request));
    }
    return root;
}

// The one element a step's target means, within its scopes.
async function element(request, purpose) {
    return find(await root(request), request.target, purpose, left(request));
}

// Retry an assertion until it holds or time runs out, as web-first
// assertions do: `{ ok, actual }`, or `{ ok: false, failure }` when its
// element couldn't be found.
async function eventually(check, timeout) {
    const deadline = Date.now() + timeout;
    for (;;) {
        let result;
        try {
            result = await check();
        } catch (error) {
            if (!(error instanceof Failure)) {
                throw error;
            }
            result = { ok: false, failure: error.message };
        }
        if (result.ok || Date.now() >= deadline) {
            return result;
        }
        await sleep(50);
    }
}

// Visible text containing exactly this, case and all.
function containing(root, text) {
    const escaped = text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
    return root.getByText(new RegExp(escaped)).filter({ visible: true });
}

// The scope, or `null` once it's gone, for assertions that something isn't
// shown: nothing is shown in a closed dialog.
async function scopeIfPresent(scope) {
    try {
        return await scope();
    } catch (error) {
        if (error instanceof Failure && error.missing) {
            return null;
        }
        throw error;
    }
}

// The checks behind each assertion, given the page, a function finding what
// steps are scoped to, and the assertion's arguments. Only assertions about
// elements look for the scope, so those about the page pass after it's gone.
const assertions = {
    see: async (page, scope, { text }) => ({ ok: (await containing(await scope(), text).count()) > 0 }),
    dontSee: async (page, scope, { text }) => {
        const root = await scopeIfPresent(scope);
        return { ok: root === null || (await containing(root, text).count()) === 0 };
    },
    visible: async (page, scope, { target }) => ({ ok: (await visible(await scope(), target)) > 0 }),
    missing: async (page, scope, { target }) => {
        const root = await scopeIfPresent(scope);
        return { ok: root === null || (await visible(root, target)) === 0 };
    },
    count: async (page, scope, { target, count }) => {
        const root = count === 0 ? await scopeIfPresent(scope) : await scope();
        const actual = root === null ? 0 : await visible(root, target);
        return { ok: actual === count, actual };
    },
    value: async (page, scope, { target, value }) => {
        const actual = await (await find(await scope(), target, "field", 0)).inputValue();
        return { ok: actual === value, actual };
    },
    checked: async (page, scope, { target, checked }) => {
        const actual = await (await find(await scope(), target, "field", 0)).isChecked();
        return { ok: actual === checked, actual };
    },
    enabled: async (page, scope, { target, enabled }) => {
        const root = await scope();
        const ways = [...strategies(root, target, "press"), ...strategies(root, target, "field")];
        const actual = await (await find(root, target, "press", 0, ways)).isEnabled();
        return { ok: actual === enabled, actual };
    },
    url: async (page, scope, { url }) => {
        const actual = page.url();
        return { ok: actual === new URL(url, actual).href, actual };
    },
    path: async (page, scope, { path }) => {
        const actual = new URL(page.url()).pathname;
        return { ok: actual === path, actual };
    },
    query: async (page, scope, { name, value }) => {
        const query = new URL(page.url()).searchParams;
        const actual = query.get(name);
        return { ok: actual === value, actual };
    },
    queryMissing: async (page, scope, { name }) => {
        const query = new URL(page.url()).searchParams;
        return { ok: !query.has(name), actual: query.get(name) };
    },
    title: async (page, scope, { title }) => {
        const actual = await page.title();
        return { ok: actual === title, actual };
    },
};

const operations = {
    async launch(request) {
        await browser(request);
    },

    async open({ browser: launch, baseURL, options, timeout, trace, title, time }) {
        // Before the context, which nothing would close if this threw.
        const allowed = new Set((options.allowNetwork ?? []).map((origin) => new URL(origin).origin));
        const context = await (await browser(launch)).newContext({
            ...contextOptions(launch.basePath, options),
            baseURL,
        });
        context.setDefaultTimeout(timeout);
        if (time !== null) {
            await context.clock.setFixedTime(time);
        }
        // Only the app and Vite answer, and sites the test allows, so tests
        // don't depend on other sites, such as a font server, being up and fast.
        await context.route(
            (url) => url.protocol.startsWith("http") && !local(url) && !allowed.has(url.origin),
            (route) => route.abort("blockedbyclient"),
        );
        // Added last, so they answer before the block, to the page's own origin too.
        for (const fake of options.fakes ?? []) {
            await context.route(fake.url, (route) =>
                route.fulfill({ status: 200, contentType: fake.contentType, body: fake.body, headers: { "access-control-allow-origin": "*" } }),
            );
        }
        if (trace) {
            await context.tracing.start({ title, screenshots: true, snapshots: true, sources: true });
        }
        return track(await context.newPage(), { context, trace, tabs: new Set() }, baseURL);
    },

    async tab({ page: id, baseURL }) {
        const { window } = entry(id);
        return track(await window.context.newPage(), window, baseURL);
    },

    // A tab closes its window once it's the window's last tab, saving its
    // trace. Pages the app opened itself, such as popups, close with it.
    async close({ page: id }) {
        const closing = pages.get(id);
        if (!closing) {
            return;
        }
        pages.delete(id);
        const { window } = closing;
        window.tabs.delete(closing);
        // Decided before anything is awaited, so only one close is the last.
        const last = window.tabs.size === 0;
        try {
            await closing.page.close();
        } finally {
            if (last) {
                try {
                    if (window.trace) {
                        await window.context.tracing.stop({ path: window.trace });
                    }
                } finally {
                    await window.context.close();
                }
            }
        }
    },

    // The application's time, which `Date` returns, or the system's again.
    // Timers keep running either way.
    async clock({ page: id, time }) {
        const { clock } = entry(id).window.context;
        if (time === null) {
            await clock.setSystemTime(new Date());
            await clock.resume();
        } else {
            await clock.setFixedTime(time);
        }
    },

    async screenshot({ page: id, path }) {
        await entry(id).page.screenshot({ path, fullPage: true });
    },

    async console({ page: id }) {
        return entry(id).console;
    },

    async pause({ page: id }) {
        await entry(id).page.pause();
    },

    async errors({ page: id }) {
        return entry(id).errors.splice(0);
    },

    async goto({ page: id, url }) {
        await entry(id).page.goto(url);
    },

    async back({ page: id }) {
        await entry(id).page.goBack();
    },

    async forward({ page: id }) {
        await entry(id).page.goForward();
    },

    async reload({ page: id }) {
        await entry(id).page.reload();
    },

    async url({ page: id }) {
        return entry(id).page.url();
    },

    async script({ page: id, expression }) {
        return entry(id).page.evaluate(expression);
    },

    async click(request) {
        await (await element(request, "click")).click({ timeout: left(request) });
    },

    async press(request) {
        await (await element(request, "press")).click({ timeout: left(request) });
    },

    async hover(request) {
        await (await element(request, "click")).hover({ timeout: left(request) });
    },

    async fill(request) {
        await (await element(request, "field")).fill(request.value, { timeout: left(request) });
    },

    async select(request) {
        await (await element(request, "field")).selectOption(request.option, { timeout: left(request) });
    },

    async check(request) {
        await (await element(request, "field")).setChecked(request.checked, { timeout: left(request) });
    },

    async radio(request) {
        const scope = await root(request);
        const { name, value } = request;
        const ways = [
            [`the radio button ${quoted(name)} with the value ${quoted(value)}`, scope.locator(`input[type=radio]${attribute("name", name)}${attribute("value", value)}`)],
            [
                `the radio button ${quoted(name)} labelled ${quoted(value)}`,
                scope.getByRole("radio", { name: value, exact: true }).and(scope.locator(attribute("name", name))),
            ],
        ];
        await (await find(scope, {}, "field", left(request), ways)).check({ timeout: left(request) });
    },

    async attach(request) {
        await (await element(request, "file")).setInputFiles(request.files, { timeout: left(request) });
    },

    async keys(request) {
        await (await element(request, "field")).press(request.keys, { timeout: left(request) });
    },

    async text(request) {
        return (await element(request, "content")).innerText({ timeout: left(request) });
    },

    async value(request) {
        return (await element(request, "field")).inputValue({ timeout: left(request) });
    },

    // The scope is found inside the retried check, so finding it and the
    // assertion share one deadline.
    async assert(request) {
        const page = entry(request.page).page;
        const scope = () => root(request, 0);
        return eventually(() => assertions[request.assertion](page, scope, request), request.timeout);
    },
};

function reply(message) {
    process.stdout.write(`${JSON.stringify(message)}\n`);
}

// Run a step as a group of the window's trace, at the test's line, so the
// trace viewer shows each step where the test took it.
async function traced(request, step) {
    const window = request.at && pages.get(request.page)?.window;
    if (!window?.trace) {
        return step();
    }
    await window.context.tracing.group(request.step, { location: request.at });
    try {
        return await step();
    } finally {
        await window.context.tracing.groupEnd();
    }
}

async function handle(line) {
    let request;
    try {
        request = JSON.parse(line);
    } catch {
        return;
    }

    if (request.timeout !== undefined) {
        request.deadline = Date.now() + request.timeout;
    }
    try {
        const operation = operations[request.op];
        if (!operation) {
            throw new Failure(`Unknown operation: ${request.op}`);
        }
        const page = pages.get(request.page)?.page;
        if (page) {
            await checkCss(page, request);
        }
        reply({ id: request.id, value: (await traced(request, () => operation(request))) ?? null });
    } catch (error) {
        reply({
            id: request.id,
            error: { message: error instanceof Failure ? error.message : String(error.message ?? error), unavailable: error.unavailable ?? false },
        });
    }
}

// The shared browser server's mode: the browser as `launch` describes it,
// and the process whose exit ends the run.
async function serve([described, watched]) {
    const { basePath, engine, headless } = JSON.parse(described);
    let server;
    try {
        server = await playwright(basePath)[engine].launchServer({ headless });
    } catch (error) {
        const failure = launchFailure(engine, error);
        reply({ error: { message: failure.message, unavailable: failure.unavailable ?? false } });
        process.exit(1);
    }
    reply({ value: server.wsEndpoint() });
    // The test process stops reading once it has the endpoint, so a later
    // write mustn't crash the browser every test shares.
    process.stdout.on("error", () => {});

    const watching = setInterval(async () => {
        try {
            process.kill(Number(watched), 0);
        } catch (error) {
            if (error.code === "ESRCH") {
                clearInterval(watching);
                await server.close();
                process.exit(0);
            }
        }
    }, 500);
}

// A promise nothing waits for, such as a response read as its page closes,
// mustn't take the helper, and every test after it, down with it.
process.on("unhandledRejection", (error) => {
    console.error(`Unhandled: ${error?.stack ?? error}`);
});

if (process.argv[1] === "serve") {
    await serve(process.argv.slice(2));
} else {
    createInterface({ input: process.stdin })
        .on("line", handle)
        .on("close", async () => {
            await Promise.allSettled([...browsers.values()].map(async (launching) => (await launching).close()));
            process.exit(0);
        });
}
