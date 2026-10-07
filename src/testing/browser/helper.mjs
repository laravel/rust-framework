// Drives Playwright for Laravel Omega's browser tests, through Playwright's
// public API. Each line on stdin is a request, `{ id, op, ...arguments }`, and
// each reply on stdout is `{ id, value }` or `{ id, error: { message, unavailable } }`.
// Requests run concurrently, since tests run in parallel. The helper exits when
// stdin closes, so a test binary that exits or is killed leaves no browsers behind.
//
// Run as `serve <base path> <engine> <headless> <pid>`, it instead launches a
// browser server for the test processes of a nextest run to share, prints its
// endpoint as a reply, and exits once process `pid`, the run, does.

import { createRequire } from 'node:module';
import { join } from 'node:path';
import { createInterface } from 'node:readline';

// `locator.filter({ visible })`.
const MINIMUM_VERSION = [1, 51];

const playwrights = new Map();
const browsers = new Map();
const pages = new Map();
let nextPage = 1;

class Failure extends Error {
    constructor(message, { unavailable = false } = {}) {
        super(message);
        this.unavailable = unavailable;
    }
}

// The app's own Playwright, as its `package.json` pins it.
function playwright(basePath) {
    if (playwrights.has(basePath)) {
        return playwrights.get(basePath);
    }

    const require = createRequire(join(basePath, 'package.json'));
    for (const name of ['@playwright/test', 'playwright', 'playwright-core']) {
        let module;
        try {
            module = require(name);
        } catch (error) {
            if (error.code === 'MODULE_NOT_FOUND') {
                continue;
            }
            throw error;
        }

        const version = require(`${name}/package.json`).version;
        const [major, minor] = version.split('.').map(Number);
        if (major < MINIMUM_VERSION[0] || (major === MINIMUM_VERSION[0] && minor < MINIMUM_VERSION[1])) {
            throw new Failure(
                `Browser tests need Playwright ${MINIMUM_VERSION.join('.')} or later, but ${basePath} has ${version}: run \`npm install --save-dev @playwright/test@latest\`.`,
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
    if (device === 'mobile') {
        options = { viewport: { width: 375, height: 812 }, deviceScaleFactor: 2, isMobile: true, hasTouch: true };
    } else if (device === 'desktop') {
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

function page(id) {
    const page = pages.get(id);
    if (!page) {
        throw new Failure(`The page was already closed.`);
    }
    return page;
}

// Served from this machine, as the app and Vite are.
function local(url) {
    return ['localhost', '127.0.0.1', '[::1]'].includes(url.hostname) || url.hostname.endsWith('.localhost');
}

// Pest's test for a string meant as CSS.
function isCss(selector) {
    if (['#', '.', '[', 'internal:'].some((prefix) => selector.startsWith(prefix))) {
        return true;
    }
    if (selector.endsWith('[]')) {
        return false;
    }
    if ([...'[]#>+~:*|^,=()'].some((character) => selector.includes(character))) {
        return true;
    }
    return /\.[a-zA-Z_-][a-zA-Z0-9_-]*/.test(selector);
}

function attribute(name, value) {
    return `[${name}=${JSON.stringify(value)}]`;
}

// The ways to find an element, in order: the first that matches wins.
function strategies(page, target, purpose) {
    if (target.css !== undefined) {
        return [[`the CSS selector ${JSON.stringify(target.css)}`, page.locator(target.css)]];
    }
    if (target.text !== undefined) {
        return [[`the text ${JSON.stringify(target.text)}`, page.getByText(target.text, { exact: true })]];
    }

    const name = target.guess;
    if (isCss(name)) {
        return [[`the CSS selector ${JSON.stringify(name)}`, page.locator(name)]];
    }
    if (name.startsWith('@')) {
        const id = name.slice(1);
        return [[`the test id ${JSON.stringify(id)}`, page.locator(`${attribute('data-testid', id)}, ${attribute('data-test', id)}`)]];
    }

    const byAttributes = [
        [`the id ${JSON.stringify(name)}`, page.locator(attribute('id', name))],
        [`the name ${JSON.stringify(name)}`, page.locator(attribute('name', name))],
    ];
    if (purpose === 'field') {
        return [
            [`the label ${JSON.stringify(name)}`, page.getByLabel(name, { exact: true })],
            ...byAttributes,
            [`the placeholder ${JSON.stringify(name)}`, page.getByPlaceholder(name, { exact: true })],
        ];
    }
    return [
        [`a button or link named ${JSON.stringify(name)}`, page.getByRole('button', { name, exact: true }).or(page.getByRole('link', { name, exact: true }))],
        [`the text ${JSON.stringify(name)}`, page.getByText(name, { exact: true })],
        ...byAttributes,
    ];
}

// A short description of an element, to tell matches apart.
async function describe(locator) {
    return locator.evaluate((element) => {
        const text = (element.innerText ?? element.textContent ?? '').trim().replace(/\s+/g, ' ').slice(0, 40);
        const attributes = ['id', 'name', 'type', 'href', 'class']
            .filter((name) => element.hasAttribute(name))
            .map((name) => ` ${name}="${element.getAttribute(name).slice(0, 40)}"`)
            .join('');
        return `<${element.tagName.toLowerCase()}${attributes}>${text}`;
    });
}

// For a name read as CSS, how to find it by its text instead.
function hint(target) {
    if (target.guess === undefined || !isCss(target.guess)) {
        return '';
    }
    return `. The name was read as CSS: use \`text(${JSON.stringify(target.guess)})\` to find it by its text`;
}

// The one visible element the target means, waiting for it to appear. File
// inputs count even when hidden, as styled ones are.
async function find(page, target, purpose, timeout) {
    const ways = strategies(page, target, purpose === 'file' ? 'field' : purpose);
    const deadline = Date.now() + timeout;

    for (;;) {
        for (const [description, locator] of ways) {
            const visible = purpose === 'file' ? locator : locator.filter({ visible: true });
            let count;
            try {
                count = await visible.count();
            } catch (error) {
                if (error.message.includes('is not a valid selector') || error.message.includes('Unexpected token')) {
                    throw new Failure(`${description} isn't valid CSS${hint(target)}.`);
                }
                throw error;
            }
            if (count === 1) {
                return visible;
            }
            if (count > 1) {
                const matches = await Promise.all([...Array(Math.min(count, 5)).keys()].map((n) => describe(visible.nth(n))));
                throw new Failure(
                    `${count} elements match ${description}, so it's unclear which one to use:\n${matches.map((match) => `    ${match}`).join('\n')}\n  Use a more specific name, or \`within\`.`,
                );
            }
        }

        if (Date.now() >= deadline) {
            throw new Failure(`No visible element matches ${ways.map(([description]) => description).join(', or ')}${hint(target)}.`);
        }
        await new Promise((resolve) => setTimeout(resolve, 50));
    }
}

// Retry an assertion until it holds or time runs out, as web-first assertions do.
async function eventually(check, timeout) {
    const deadline = Date.now() + timeout;
    for (;;) {
        if (await check()) {
            return true;
        }
        if (Date.now() >= deadline) {
            return false;
        }
        await new Promise((resolve) => setTimeout(resolve, 50));
    }
}

// Visible text containing exactly this, case and all.
function containing(page, text) {
    const escaped = text.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
    return page.getByText(new RegExp(escaped)).filter({ visible: true });
}

const operations = {
    async launch(request) {
        await browser(request);
    },

    async open({ browser: launch, baseURL, options, timeout }) {
        const context = await (await browser(launch)).newContext({
            ...contextOptions(launch.basePath, options),
            baseURL,
        });
        context.setDefaultTimeout(timeout);
        // Only the app and Vite answer, so tests don't depend on other sites,
        // such as a font server, being up and fast.
        await context.route((url) => url.protocol.startsWith('http') && !local(url), (route) => route.abort('blockedbyclient'));
        const id = nextPage++;
        pages.set(id, { context, page: await context.newPage() });
        return id;
    },

    async close({ page: id }) {
        const entry = pages.get(id);
        pages.delete(id);
        await entry?.context.close();
    },

    async goto({ page: id, url }) {
        await page(id).page.goto(url);
    },

    async url({ page: id }) {
        return page(id).page.url();
    },

    async click({ page: id, target, timeout }) {
        await (await find(page(id).page, target, 'click', timeout)).click();
    },

    async fill({ page: id, target, value, timeout }) {
        await (await find(page(id).page, target, 'field', timeout)).fill(value);
    },

    async attach({ page: id, target, files, timeout }) {
        await (await find(page(id).page, target, 'file', timeout)).setInputFiles(files);
    },

    async see({ page: id, text, timeout }) {
        const current = page(id).page;
        return eventually(async () => (await containing(current, text).count()) > 0, timeout);
    },

    async dontSee({ page: id, text, timeout }) {
        const current = page(id).page;
        return eventually(async () => (await containing(current, text).count()) === 0, timeout);
    },
};

function reply(message) {
    process.stdout.write(`${JSON.stringify(message)}\n`);
}

async function handle(line) {
    let request;
    try {
        request = JSON.parse(line);
    } catch {
        return;
    }

    try {
        const operation = operations[request.op];
        if (!operation) {
            throw new Failure(`Unknown operation: ${request.op}`);
        }
        reply({ id: request.id, value: (await operation(request)) ?? null });
    } catch (error) {
        reply({
            id: request.id,
            error: { message: error instanceof Failure ? error.message : String(error.message ?? error), unavailable: error.unavailable ?? false },
        });
    }
}

// The shared browser server's mode.
async function serve([basePath, engine, headless, watched]) {
    let server;
    try {
        server = await playwright(basePath)[engine].launchServer({ headless: headless === 'true' });
    } catch (error) {
        const failure = launchFailure(engine, error);
        reply({ error: { message: failure.message, unavailable: failure.unavailable ?? false } });
        process.exit(1);
    }
    reply({ value: server.wsEndpoint() });

    const watching = setInterval(async () => {
        try {
            process.kill(Number(watched), 0);
        } catch (error) {
            if (error.code === 'ESRCH') {
                clearInterval(watching);
                await server.close();
                process.exit(0);
            }
        }
    }, 500);
}

if (process.argv[1] === 'serve') {
    await serve(process.argv.slice(2));
} else {
    createInterface({ input: process.stdin })
        .on('line', handle)
        .on('close', async () => {
            await Promise.allSettled([...browsers.values()].map(async (launching) => (await launching).close()));
            process.exit(0);
        });
}
