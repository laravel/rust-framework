// The web APIs that Inertia's SSR bundles reach for and V8 leaves to its host, and the glue that
// renders a page with the bundle's render function. Laravel runs this script in each isolate before
// it loads the bundle, then calls the function it evaluates to with the native functions below.
(host) => {
    const describe = (value) => {
        if (value instanceof Error) {
            return value.stack ?? String(value);
        }

        if (typeof value === 'object' && value !== null) {
            try {
                return JSON.stringify(value);
            } catch {
                return String(value);
            }
        }

        return String(value);
    };

    const write =
        (level) =>
        (...values) =>
            host.log(level, values.map(describe).join(' '));

    globalThis.console = {
        debug: write('debug'),
        error: write('error'),
        info: write('info'),
        log: write('info'),
        trace: write('debug'),
        warn: write('warn'),
    };

    const report = (error) => console.error(error);

    globalThis.queueMicrotask = (callback) => {
        Promise.resolve().then(callback).catch(report);
    };

    // Timers run while a render waits for them, in the order they're due, without waiting out
    // their delays. No timer runs between renders...
    const timers = new Map();
    let nextTimer = 1;
    let clock = 0;

    const schedule = (callback, delay, args, repeats) => {
        const id = nextTimer++;
        const wait = Math.max(0, Number(delay) || 0);
        timers.set(id, { callback, args, due: clock + wait, every: repeats ? Math.max(1, wait) : null });

        return id;
    };

    globalThis.setTimeout = (callback, delay, ...args) => schedule(callback, delay, args, false);
    globalThis.setInterval = (callback, delay, ...args) => schedule(callback, delay, args, true);
    globalThis.clearTimeout = (id) => void timers.delete(id);
    globalThis.clearInterval = globalThis.clearTimeout;

    const runTimer = () => {
        let next = null;
        for (const entry of timers) {
            if (next === null || entry[1].due < next[1].due) {
                next = entry;
            }
        }
        if (next === null) {
            return false;
        }

        const [id, timer] = next;
        clock = timer.due;
        if (timer.every === null) {
            timers.delete(id);
        } else {
            timer.due += timer.every;
        }

        try {
            if (typeof timer.callback === 'function') {
                timer.callback(...timer.args);
            }
        } catch (error) {
            report(error);
        }

        return true;
    };

    class MessagePort {
        onmessage = null;
        #peer = null;

        static pair() {
            const [first, second] = [new MessagePort(), new MessagePort()];
            first.#peer = second;
            second.#peer = first;

            return [first, second];
        }

        postMessage(data) {
            const peer = this.#peer;
            setTimeout(() => peer.onmessage?.({ data }));
        }

        start() {}

        close() {}
    }

    globalThis.MessageChannel = class MessageChannel {
        constructor() {
            [this.port1, this.port2] = MessagePort.pair();
        }
    };

    globalThis.TextEncoder = class TextEncoder {
        get encoding() {
            return 'utf-8';
        }

        encode(input = '') {
            return host.encode(String(input));
        }

        encodeInto(input, destination) {
            let read = 0;
            let written = 0;
            for (const character of String(input)) {
                const bytes = host.encode(character);
                if (written + bytes.length > destination.length) {
                    break;
                }
                destination.set(bytes, written);
                read += character.length;
                written += bytes.length;
            }

            return { read, written };
        }
    };

    globalThis.TextDecoder = class TextDecoder {
        get encoding() {
            return 'utf-8';
        }

        decode(input) {
            if (input === undefined) {
                return '';
            }

            const bytes = ArrayBuffer.isView(input)
                ? new Uint8Array(input.buffer, input.byteOffset, input.byteLength)
                : new Uint8Array(input);

            return host.decode(bytes);
        }
    };

    // Inertia checks whether a link or form's data holds files before it builds a URL, so these
    // classes exist for `instanceof`. A render has no files to send...
    class Blob {
        #size;
        #type;

        constructor(parts = [], options = {}) {
            this.#size = Array.from(parts).reduce((size, part) => size + (part?.size ?? part?.byteLength ?? host.encode(String(part)).length), 0);
            this.#type = String(options.type ?? '').toLowerCase();
        }

        get size() {
            return this.#size;
        }

        get type() {
            return this.#type;
        }
    }

    globalThis.Blob = Blob;

    globalThis.File = class File extends Blob {
        #name;
        #lastModified;

        constructor(parts, name, options = {}) {
            super(parts, options);
            this.#name = String(name);
            this.#lastModified = options.lastModified ?? Date.now();
        }

        get name() {
            return this.#name;
        }

        get lastModified() {
            return this.#lastModified;
        }
    };

    globalThis.FormData = class FormData {
        #pairs = [];

        append(name, value) {
            this.#pairs.push([String(name), value instanceof Blob ? value : String(value)]);
        }

        delete(name) {
            this.#pairs = this.#pairs.filter(([key]) => key !== String(name));
        }

        get(name) {
            return this.#pairs.find(([key]) => key === String(name))?.[1] ?? null;
        }

        getAll(name) {
            return this.#pairs.filter(([key]) => key === String(name)).map(([, value]) => value);
        }

        has(name) {
            return this.#pairs.some(([key]) => key === String(name));
        }

        set(name, value) {
            const position = this.#pairs.findIndex(([key]) => key === String(name));
            if (position === -1) {
                this.append(name, value);

                return;
            }

            this.#pairs[position] = [String(name), value instanceof Blob ? value : String(value)];
            this.#pairs = this.#pairs.filter(([key], other) => other <= position || key !== String(name));
        }

        forEach(callback, thisArg) {
            for (const [name, value] of this.#pairs) {
                callback.call(thisArg, value, name, this);
            }
        }

        *entries() {
            yield* this.#pairs.map(([name, value]) => [name, value]);
        }

        *keys() {
            yield* this.#pairs.map(([name]) => name);
        }

        *values() {
            yield* this.#pairs.map(([, value]) => value);
        }

        [Symbol.iterator]() {
            return this.entries();
        }
    };

    // `URL` parses with the `url` crate, which follows the same WHATWG standard as browsers and
    // Node, so links render with the same `href` as they do in Node...
    const parts = ['href', 'origin', 'protocol', 'username', 'password', 'host', 'hostname', 'port', 'pathname', 'search', 'hash'];

    class URLSearchParams {
        #pairs = [];
        #url = null;

        constructor(init = '') {
            if (typeof init === 'object' && init !== null) {
                const pairs = typeof init[Symbol.iterator] === 'function' ? init : Object.entries(init);
                for (const [name, value] of pairs) {
                    this.#pairs.push([String(name), String(value)]);
                }
            } else {
                this.#read(String(init));
            }
        }

        static attach(params, url, search) {
            params.#url = url;
            params.#read(search);

            return params;
        }

        static refresh(params, search) {
            params.#read(search);
        }

        #read(search) {
            const flat = host.parseQuery(search.startsWith('?') ? search.slice(1) : search);
            this.#pairs = [];
            for (let position = 0; position < flat.length; position += 2) {
                this.#pairs.push([flat[position], flat[position + 1]]);
            }
        }

        #update() {
            this.#url?.[setSearch](this.toString());
        }

        get size() {
            return this.#pairs.length;
        }

        append(name, value) {
            this.#pairs.push([String(name), String(value)]);
            this.#update();
        }

        delete(name, value) {
            this.#pairs = this.#pairs.filter(
                ([key, current]) => key !== String(name) || (value !== undefined && current !== String(value)),
            );
            this.#update();
        }

        get(name) {
            return this.#pairs.find(([key]) => key === String(name))?.[1] ?? null;
        }

        getAll(name) {
            return this.#pairs.filter(([key]) => key === String(name)).map(([, value]) => value);
        }

        has(name, value) {
            return this.#pairs.some(([key, current]) => key === String(name) && (value === undefined || current === String(value)));
        }

        set(name, value) {
            const position = this.#pairs.findIndex(([key]) => key === String(name));
            if (position === -1) {
                this.append(name, value);

                return;
            }

            this.#pairs[position] = [String(name), String(value)];
            this.#pairs = this.#pairs.filter(([key], other) => other <= position || key !== String(name));
            this.#update();
        }

        sort() {
            this.#pairs.sort(([first], [second]) => (first < second ? -1 : first > second ? 1 : 0));
            this.#update();
        }

        forEach(callback, thisArg) {
            for (const [name, value] of this.#pairs) {
                callback.call(thisArg, value, name, this);
            }
        }

        *entries() {
            yield* this.#pairs.map(([name, value]) => [name, value]);
        }

        *keys() {
            yield* this.#pairs.map(([name]) => name);
        }

        *values() {
            yield* this.#pairs.map(([, value]) => value);
        }

        [Symbol.iterator]() {
            return this.entries();
        }

        toString() {
            return host.serializeQuery(this.#pairs.flat());
        }
    }

    const setSearch = Symbol('setSearch');

    class URL {
        #parts;
        #searchParams = null;

        constructor(url, base) {
            this.#parts = host.parseUrl(String(url), base === undefined ? undefined : String(base));
        }

        static canParse(url, base) {
            try {
                new URL(url, base);

                return true;
            } catch {
                return false;
            }
        }

        static parse(url, base) {
            try {
                return new URL(url, base);
            } catch {
                return null;
            }
        }

        #set(part, value) {
            this.#parts = host.setUrl(this.#parts[0], part, String(value));
            if (this.#searchParams !== null) {
                URLSearchParams.refresh(this.#searchParams, this.search);
            }
        }

        [setSearch](search) {
            this.#parts = host.setUrl(this.#parts[0], 'search', search);
        }

        get searchParams() {
            this.#searchParams ??= URLSearchParams.attach(new URLSearchParams(), this, this.search);

            return this.#searchParams;
        }

        toString() {
            return this.href;
        }

        toJSON() {
            return this.href;
        }

        static {
            parts.forEach((part, position) => {
                Object.defineProperty(URL.prototype, part, {
                    configurable: true,
                    enumerable: true,
                    get() {
                        return this.#parts[position];
                    },
                    set:
                        part === 'origin'
                            ? undefined
                            : function (value) {
                                  this.#set(part, value);
                              },
                });
            });
        }
    }

    globalThis.URL = URL;
    globalThis.URLSearchParams = URLSearchParams;

    // Inertia's SSR entry starts its Node server with `createServer` from `@inertiajs/*/server`,
    // which imports these Node modules. Laravel renders pages without that server, so the bundle
    // gets modules that start nothing...
    const server = {
        close() {
            return this;
        },
        listen() {
            return this;
        },
        on() {
            return this;
        },
    };

    const builtins = {
        cluster: { isMaster: true, isPrimary: true, isWorker: false, workers: {}, fork() {}, on() {} },
        fs: {
            existsSync: () => false,
            readFileSync() {
                throw new Error('The SSR bundle runs without a file system.');
            },
        },
        http: { createServer: () => server },
        os: { availableParallelism: () => 1, cpus: () => [] },
        path: {
            sep: '/',
            basename: (path) => String(path).split('/').pop(),
            dirname: (path) => String(path).split('/').slice(0, -1).join('/') || '.',
            join: (...paths) => paths.join('/'),
            resolve: (...paths) => paths.join('/'),
        },
        process: { argv: [], env: {}, platform: 'linux', cwd: () => '/', exit() {}, nextTick: queueMicrotask },
    };
    builtins.https = builtins.http;

    // Inertia's server revives the big integers that a page marks when `preserveBigIntegers` is on...
    const marker = '$bigint';

    const reviveEach = (value) => {
        for (const key of Object.keys(value)) {
            value[key] = revive(value[key]);
        }
    };

    const revive = (value) => {
        if (value === null || typeof value !== 'object') {
            return value;
        }
        if (typeof value[marker] === 'string') {
            return BigInt(value[marker]);
        }
        reviveEach(value);

        return value;
    };

    const parsePage = (json) => {
        const page = JSON.parse(json);
        if (page?.preserveBigIntegers === true && json.includes(`"${marker}"`)) {
            reviveEach(page);
        }

        return page;
    };

    // Renders a page as Inertia's server does, which also silences warnings meanwhile. The timers
    // a render leaves behind are dropped, since no event loop runs between renders to run them...
    const prepare = (renderPage) => async (json) => {
        const warn = console.warn;
        console.warn = () => {};

        try {
            return JSON.stringify((await renderPage(parsePage(json))) ?? null);
        } finally {
            console.warn = warn;
            timers.clear();
        }
    };

    return { builtins, prepare, runTimer };
};
