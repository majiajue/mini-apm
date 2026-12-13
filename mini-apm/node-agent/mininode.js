'use strict';
// mini-apm Node.js 探针（零依赖）。用法：
//   代码首行 require('../mininode') 或 NODE_OPTIONS="--require /abs/path/mininode.js"
// 埋点：http.createServer（入口）+ http/https.request、原生 fetch（出口），
// traceparent 提取/注入，链路按请求组装、异步 gzip 上报，另报进程注册与运行时指标。
const http = require('http');
const https = require('https');
const fs = require('fs');
const zlib = require('zlib');
const crypto = require('crypto');
const os = require('os');
const { AsyncLocalStorage } = require('async_hooks');

function setting(name, fallback, min, max) {
  const raw = process.env[name];
  const n = raw && raw.trim() ? Number(raw) : NaN;
  return Number.isFinite(n) ? Math.max(min, Math.min(max, n)) : fallback;
}

const CONF = {
  service: process.env.MINI_SERVICE || 'node-service',
  collector: process.env.MINI_COLLECTOR || 'http://127.0.0.1:7070',
  instance: os.hostname() + '-' + process.pid,
  flushMs: setting('MINI_FLUSH_MS', 5000, 100, 3600000),
  capacity: Math.floor(setting('MINI_QUEUE_CAPACITY', 8192, 8, 65536)),
  bytes: Math.floor(setting('MINI_QUEUE_BYTES', 2097152, 65536, 8388608)),
  batch: Math.floor(setting('MINI_BATCH_SIZE', 64, 1, 64)),
  maxSpans: Math.floor(setting('MINI_TRACE_MAX_SPANS', 256, 1, 1024)),
  rate: setting('MINI_SAMPLING_RATE', 1, 0, 1),
  slowMs: setting('MINI_SLOW_MS', 800, 1, 3600000),
};

const als = new AsyncLocalStorage();
// 打补丁前留一份原始 http.request 给上报用（避开自己的埋点）
const rawHttpRequest = http.request;
const rawHttpsRequest = https.request;
const ingestAuthorization = readIngestAuthorization();
// Export sockets must never keep an otherwise idle process alive or affect
// the application's global connection pool.
const exportAgent = CONF.collector.startsWith('https:')
  ? new https.Agent({ keepAlive: true, maxSockets: 1 })
  : new http.Agent({ keepAlive: true, maxSockets: 1 });

function readIngestAuthorization() {
  const location = process.env.MINI_INGEST_TOKEN_FILE;
  if (!location) return null;
  try {
    if (!fs.statSync(location).isFile()) throw new Error();
    const fd = fs.openSync(location, 'r');
    try {
      const bytes = Buffer.alloc(257);
      const length = fs.readSync(fd, bytes);
      const token = bytes.subarray(0, length).toString('utf8').trim();
      if (length <= 256 && /^[A-Za-z0-9_-]{32,128}$/.test(token)) return 'Bearer ' + token;
    } finally {
      fs.closeSync(fd);
    }
  } catch {}
  console.error('[mininode] invalid ingest token file; export disabled');
  return false;
}

const id16 = () => crypto.randomBytes(8).toString('hex');
const id32 = () => crypto.randomBytes(16).toString('hex');
const EPOCH_US_AT_START = BigInt(Date.now()) * 1000n - process.hrtime.bigint() / 1000n;
const nowUs = () => Number(EPOCH_US_AT_START + process.hrtime.bigint() / 1000n);

function parseTraceparent(h) {
  if (!h) return null;
  const p = String(h).split('-');
  if (p.length === 4 && /^[0-9a-f]{32}$/.test(p[1]) && /^[0-9a-f]{16}$/.test(p[2])) {
    return { traceId: p[1], spanId: p[2] };
  }
  return null;
}

const traceparent = (ctx) => `00-${ctx.traceId}-${ctx.spanId}-01`;

// ---- 按本地入口组装链路，跨进程父 ID 不改变本地根节点 ----
const origCreateServer = http.createServer;
http.createServer = function (...args) {
  const li = args.findIndex((a) => typeof a === 'function');
  if (li >= 0) {
    const listener = args[li];
    args[li] = function (req, res) {
      const parent = parseTraceparent(req.headers.traceparent);
      const method = (req.method || '?').slice(0, 64);
      const url = (req.url || '/').slice(0, 4096);
      const root = {
        traceId: parent ? parent.traceId : id32(), spanId: id16(), parentId: parent ? parent.spanId : null,
        kind: 'ENTRY', component: 'http-server', name: method + ' ' + url,
        startMicros: nowUs(), durationMicros: 0, error: false,
        tags: { 'http.method': method, 'http.url': url },
      };
      const ctx = { root, children: [], dropped: 0 };
      const finish = () => {
        if (!ctx.root) return;
        root.durationMicros = Math.max(1, nowUs() - root.startMicros);
        if (res.headersSent) root.tags['http.status_code'] = res.statusCode;
        root.error = !res.writableFinished || res.statusCode >= 500;
        complete(ctx);
      };
      res.once('finish', finish);
      res.once('close', finish);
      return als.run(ctx, () => listener.call(this, req, res));
    };
  }
  return origCreateServer.apply(this, args);
};

function canStartExit(ctx) {
  if (!ctx) return true;
  if (!ctx.root) return false;
  if (ctx.children.length < CONF.maxSpans - 1) return true;
  ctx.dropped++;
  return false;
}

function newExit(ctx, method, address) {
  return {
    traceId: ctx ? ctx.root.traceId : id32(), spanId: id16(), parentId: ctx ? ctx.root.spanId : null,
    kind: 'EXIT', component: 'http-client', name: method + ' ' + address,
    startMicros: nowUs(), durationMicros: 0, error: false,
    tags: { 'http.method': method, 'http.url': address },
  };
}

function endExit(ctx, span, status, failed) {
  if (span.durationMicros) return;
  span.durationMicros = Math.max(1, nowUs() - span.startMicros);
  if (status) span.tags['http.status_code'] = status;
  span.error = failed || status >= 500;
  if (!ctx) complete({ root: span, children: [], dropped: 0 });
}

// Node's native fetch uses Undici, bypassing http.request. Time to response
// headers only. Do not read, clone or lock the application's body streams.
const rawFetch = globalThis.fetch;
// Presence checks only: reading Node's lazy Headers getter loads all of Undici.
if (typeof rawFetch === 'function' && 'Headers' in globalThis && 'Request' in globalThis) {
  globalThis.fetch = async function fetch(input, init) {
    const ctx = als.getStore();
    const request = input instanceof Request ? input : null;
    if (!request && typeof input !== 'string' && !(input instanceof URL)) {
      return rawFetch.apply(this, arguments);
    }
    let url;
    try {
      url = new URL(request ? request.url : input);
    } catch {
      return rawFetch.apply(this, arguments);
    }
    if (!['http:', 'https:'].includes(url.protocol) || !canStartExit(ctx)) {
      return rawFetch.apply(this, arguments);
    }
    const method = String(init?.method ?? request?.method ?? 'GET').slice(0, 64);
    const span = newExit(ctx, method, (url.host + url.pathname).slice(0, 4096));
    if (ctx) ctx.children.push(span);
    try {
      const supplied = init?.headers;
      const headers = new Headers(supplied === undefined ? request?.headers : supplied);
      headers.set('traceparent', traceparent(span));
      const options = Object.create(init ?? null, { headers: { value: headers, enumerable: true } });
      const response = await rawFetch.call(this, input, options);
      endExit(ctx, span, response.status, false);
      return response;
    } catch (err) {
      endExit(ctx, span, undefined, true);
      throw err;
    }
  };
}

// Preserve both request(options, cb) and request(url, options, cb). Never
// change a caller's header object or swallow application error events.
function patchClient(mod) {
  const origRequest = mod.request;
  mod.request = function (...args) {
    const ctx = als.getStore();
    if (!canStartExit(ctx)) return origRequest.apply(mod, args);
    const url = typeof args[0] === 'string' ? new URL(args[0]) : args[0] instanceof URL ? args[0] : null;
    const index = url ? 1 : 0;
    const opts = typeof args[index] === 'object' && args[index] ? { ...args[index] } : {};
    const method = String(opts.method || 'GET').slice(0, 64);
    const host = opts.hostname || opts.host || url?.hostname || 'localhost';
    const port = opts.port || url?.port;
    const path = opts.path || (url ? url.pathname + url.search : '/');
    const address = (host + (port ? ':' + port : '') + path).slice(0, 4096);
    const span = newExit(ctx, method, address);
    if (Array.isArray(opts.headers)) {
      const headers = [];
      for (let i = 0; i < opts.headers.length; i += 2) {
        if (String(opts.headers[i]).toLowerCase() !== 'traceparent') headers.push(opts.headers[i], opts.headers[i + 1]);
      }
      opts.headers = headers.concat('traceparent', traceparent(span));
    } else {
      opts.headers = { ...opts.headers };
      for (const key of Object.keys(opts.headers)) {
        if (key.toLowerCase() === 'traceparent') delete opts.headers[key];
      }
      opts.headers.traceparent = traceparent(span);
    }
    if (typeof args[index] === 'function') args.splice(index, 0, opts);
    else args[index] = opts;
    const req = origRequest.apply(mod, args);
    if (ctx) ctx.children.push(span);
    function end() {
      endExit(ctx, span, req.res?.statusCode, !req.res?.complete);
    }
    // Do not add a response listener to a bare request: that changes Node's
    // automatic handling of unconsumed responses.
    if (req.listenerCount('response')) {
      req.prependOnceListener('response', res => res.once('end', end));
    }
    req.once('close', end);
    return req;
  };
  mod.get = function (...args) {
    const req = mod.request(...args);
    req.end();
    return req;
  };
}
patchClient(http);
patchClient(https);

const TRACES = '/v1/traces';
const queue = [];
const counters = {
  'agent.export.pending': 0, 'agent.export.bytes': 0, 'agent.export.peak.bytes': 0,
  'agent.export.limit.bytes': CONF.bytes, 'agent.export.dropped.capacity': 0,
  'agent.export.dropped.oversize': 0, 'agent.export.dropped.send': 0,
  'agent.export.batched.traces': 0, 'agent.trace.truncated': 0, 'agent.trace.dropped.spans': 0,
};
const budget = (n, important) => important ? n : n - Math.floor(n / 8);
let sending = false;
let negotiated = false;

function complete(ctx) {
  const { root, children } = ctx;
  // A timer created by the application can outlive the request. Release all
  // references from AsyncLocalStorage even for an unsampled request.
  ctx.root = null;
  ctx.children = null;
  const important = root.error || root.durationMicros >= CONF.slowMs * 1000;
  if (!important && CONF.rate < 1 && Math.random() >= CONF.rate) return;
  if (!hasRoom(important)) return;
  const header = JSON.stringify({ traceId: root.traceId, service: CONF.service, instance: CONF.instance,
    rootSpanId: root.spanId }).slice(0, -1) + ',"spans":[';
  let first = JSON.stringify(root);
  let left = Math.min(1048576, budget(CONF.bytes, important)) - Buffer.byteLength(header + first) - 128;
  const parts = [];
  for (const child of children) {
    if (!child.durationMicros) {
      child.durationMicros = Math.max(1, nowUs() - child.startMicros);
      child.tags['mini_apm.incomplete'] = true;
    }
    const json = JSON.stringify(child);
    left -= 1 + Buffer.byteLength(json);
    if (left < 0) break;
    parts.push(',', json);
  }
  const dropped = ctx.dropped + children.length - parts.length / 2;
  if (dropped) {
    counters['agent.trace.truncated']++;
    counters['agent.trace.dropped.spans'] += dropped;
    root.tags['mini_apm.spans.dropped'] = dropped;
    root.tags['mini_apm.spans.limit'] = CONF.maxSpans;
    first = JSON.stringify(root);
  }
  enqueue(TRACES, header + first + parts.join('') + ']}', important);
}

function hasRoom(important, size = 1) {
  if (ingestAuthorization === false) return false;
  if (counters['agent.export.pending'] >= budget(CONF.capacity, important)
      || counters['agent.export.bytes'] + size > budget(CONF.bytes, important)) {
    counters['agent.export.dropped.capacity']++;
    return false;
  }
  return true;
}

function enqueue(path, json, important = false) {
  const size = Buffer.byteLength(json);
  if (size > Math.min(CONF.bytes, 1048576)) {
    counters['agent.export.dropped.oversize']++;
    return;
  }
  if (!hasRoom(important, size)) return;
  queue.push({ path, body: Buffer.from(json) });
  counters['agent.export.pending']++;
  counters['agent.export.bytes'] += size;
  counters['agent.export.peak.bytes'] = Math.max(counters['agent.export.peak.bytes'], counters['agent.export.bytes']);
  if (!sending) {
    sending = true;
    als.exit(() => setImmediate(drain));
  }
}

function post(path, obj) {
  enqueue(path, JSON.stringify(obj));
}

function send(path, gz, grouped) {
  return new Promise((resolve) => {
    let timer;
    const done = (status = 0, batch = false) => {
      clearTimeout(timer);
      resolve({ status, batch });
    };
    const target = new URL(CONF.collector + path);
    const raw = target.protocol === 'https:' ? rawHttpsRequest : rawHttpRequest;
    const req = raw(target, {
      method: 'POST', agent: exportAgent,
      headers: {
        'Content-Type': 'application/json', 'Content-Encoding': 'gzip',
        'X-Mini-Version': '1', 'X-Mini-Encoding': 'gzip', 'Content-Length': gz.length,
        ...(grouped ? { 'X-Mini-Trace-Batch': '1' } : {}),
        ...(ingestAuthorization ? { Authorization: ingestAuthorization } : {}),
      },
    }, res => {
      res.once('error', () => done());
      res.once('end', () => done(res.statusCode, res.headers['x-mini-trace-batch'] === '1'));
      res.resume();
    });
    req.on('socket', socket => socket.unref());
    timer = setTimeout(() => req.destroy(new Error('export timeout')), 5000).unref();
    req.once('error', () => done());
    req.end(gz);
  });
}

const gzip = require('util').promisify(zlib.gzip);
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms).unref());
async function drain() {
  while (queue.length) {
    const { path, body } = queue[0];
    let count = 1;
    let bytes = body.length;
    if (path === TRACES && negotiated) {
      while (count < CONF.batch && count < queue.length && queue[count].path === path) {
        const next = queue[count].body.length;
        if (bytes + next + count + 2 > 262144) break;
        bytes += next;
        count++;
      }
    }
    let ok = false;
    try {
      const data = count === 1 ? body : '[' + queue.slice(0, count).map(item => item.body.toString()).join(',') + ']';
      const gz = await gzip(data, { level: 1 });
      for (let attempt = 0; attempt < 3; attempt++) {
        if (attempt) await sleep(100 << attempt);
        const { status, batch } = await send(path, gz, count > 1);
        ok = status >= 200 && status < 300;
        if (path === TRACES) negotiated = ok && batch;
        if (ok) break;
        if (count > 1 && [400, 404, 413, 415, 422].includes(status)) {
          count = 0; // Retry the same queue head as a single trace without releasing the budget.
          break;
        }
        if (status && status < 500 && status !== 429) break;
      }
    } catch {
      negotiated = false;
    }
    if (!count) continue;
    queue.splice(0, count);
    counters['agent.export.pending'] -= count;
    counters['agent.export.bytes'] -= bytes;
    if (!ok) {
      counters['agent.export.dropped.send'] += count;
      await sleep(600);
    } else if (count > 1) {
      counters['agent.export.batched.traces'] += count;
    }
  }
  sending = false;
}

let lastCpu = process.cpuUsage();
let lastCpuAt = Date.now();
function metrics() {
  const now = Date.now();
  const cpu = process.cpuUsage(lastCpu);
  const wall = Math.max(1, now - lastCpuAt);
  lastCpu = process.cpuUsage();
  lastCpuAt = now;
  const mem = process.memoryUsage();
  post('/v1/metrics', {
    service: CONF.service, instance: CONF.instance, language: 'nodejs', timestamp: now,
    metrics: [
      ...Object.entries(counters).map(([name, value]) => ({ name, type: 'gauge', value, labels: {} })),
      { name: 'node.heap.used', type: 'gauge', value: mem.heapUsed, labels: {} },
      { name: 'node.heap.total', type: 'gauge', value: mem.heapTotal, labels: {} },
      { name: 'node.rss', type: 'gauge', value: mem.rss, labels: {} },
      { name: 'proc.cpu.percent', type: 'gauge', value: Math.round(((cpu.user + cpu.system) / 1000 / wall) * 1000) / 10, labels: {} },
    ],
  });
}

console.log('[mininode] agent loaded: service=%s instance=%s', CONF.service, CONF.instance);
function linuxProcessId() {
  if (process.platform !== 'linux') return undefined;
  try {
    const stat = fs.readFileSync('/proc/self/stat', 'latin1');
    const ticks = stat.slice(stat.lastIndexOf(')') + 2).split(' ')[19];
    const identity = [fs.readFileSync('/proc/sys/kernel/random/boot_id', 'ascii').trim(),
      fs.readlinkSync('/proc/self/ns/pid'), process.pid, ticks].join(':');
    return crypto.createHash('sha256').update(identity).digest('hex');
  } catch (_) { return undefined; }
}

post('/v1/processes', {
  service: CONF.service, instance: CONF.instance, language: 'nodejs',
  pid: process.pid, linuxProcessId: linuxProcessId(), host: os.hostname(), user: os.userInfo().username || '',
  runtime: 'node ' + process.version, agentVersion: '0.1.0',
  startedAt: Date.now(), environment: process.env.MINI_ENV || 'local', vmOptions: null,
});
post('/v1/events', {
  service: CONF.service, instance: CONF.instance, language: 'nodejs',
  timestamp: Date.now(), type: 'agent-start', message: 'node agent loaded',
});
setInterval(metrics, CONF.flushMs).unref();
