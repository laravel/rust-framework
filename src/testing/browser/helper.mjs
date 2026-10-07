// Drives Playwright for Laravel Omega's browser tests, through Playwright's
// public API. Each line on stdin is a request, `{ id, op, ...arguments }`, and
// each reply on stdout is `{ id, value }` or `{ id, error: { message, unavailable } }`.
// Requests run concurrently, since tests run in parallel. The helper exits when
// stdin closes, so a test binary that exits or is killed leaves no browsers behind.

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

function browser(basePath, engine) {
    const key = `${basePath}\0${engine}`;
    if (!browsers.has(key)) {
        const launching = playwright(basePath)[engine].launch().catch((error) => {
            browsers.delete(key);
            if (error.message.includes("Executable doesn't exist")) {
                throw new Failure(
                    `Playwright's ${engine} isn't installed: run \`npx playwright install ${engine}\`.`,
                    { unavailable: true },
                );
            }
            throw error;
        });
        browsers.set(key, launching);
    }
    return browsers.get(key);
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

// The one visible element the target means, waiting for it to appear.
async function find(page, target, purpose, timeout) {
    const ways = strategies(page, target, purpose);
    const deadline = Date.now() + timeout;

    for (;;) {
        for (const [description, locator] of ways) {
            const visible = locator.filter({ visible: true });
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
    async launch({ basePath, engine }) {
        await browser(basePath, engine);
    },

    async open({ basePath, engine, baseURL, timeout }) {
        const context = await (await browser(basePath, engine)).newContext({ baseURL });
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

createInterface({ input: process.stdin }).on('line', handle).on('close', async () => {
    await Promise.allSettled([...browsers.values()].map(async (launching) => (await launching).close()));
    process.exit(0);
});
