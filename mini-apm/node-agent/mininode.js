'use strict';
// mini-apm Node.js 探针（零依赖）。用法：
//   代码首行 require('../mininode') 或 NODE_OPTIONS="--require /abs/path/mininode.js"
// 埋点：http.createServer（入口）+ http/https.request（出口），
// traceparent 提取/注入，span 5 秒批量 gzip 上报，另报进程注册与运行时指标。
const http = require('http');
const https = require('https');
const fs = require('fs');
const zlib = require('zlib');
const crypto = require('crypto');
const os = require('os');
const { AsyncLocalStorage } = require('async_hooks');

const CONF = {
  service: process.env.MINI_SERVICE || 'node-service',
  collector: process.env.MINI_COLLECTOR || 'http://127.0.0.1:7070',
  instance: os.hostname() + '-' + process.pid,
  flushMs: parseInt(process.env.MINI_FLUSH_MS || '5000', 10),
};

const als = new AsyncLocalStorage();
const spans = [];
let dropped = 0;
let inExport = false;
// 打补丁前留一份原始 http.request 给上报用（避开自己的埋点）
const rawHttpRequest = http.request;
const rawHttpsRequest = https.request;
const ingestAuthorization = readIngestAuthorization();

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

function record(span) {
  if (spans.length < 8192) {
    spans.push(span);
  } else {
    dropped++;
  }
}

function parseTraceparent(h) {
  if (!h) return null;
  const p = String(h).split('-');
  if (p.length === 4 && /^[0-9a-f]{32}$/.test(p[1]) && /^[0-9a-f]{16}$/.test(p[2])) {
    return { traceId: p[1], spanId: p[2] };
  }
  return null;
}

const traceparent = (ctx) => `00-${ctx.traceId}-${ctx.spanId}-01`;

// ---- 入口：http.createServer ----
const origCreateServer = http.createServer;
http.createServer = function (...args) {
  const li = args.findIndex((a) => typeof a === 'function');
  if (li >= 0) {
    const listener = args[li];
    args[li] = function (req, res) {
      const parent = parseTraceparent(req.headers['traceparent']);
      const traceId = parent ? parent.traceId : id32();
      const spanId = id16();
      const start = nowUs();
      const span = {
        traceId, spanId, parentId: parent ? parent.spanId : null,
        kind: 'ENTRY', component: 'http-server',
        name: req.method + ' ' + req.url,
        startMicros: start, durationMicros: 0, error: false,
        tags: { 'http.method': req.method, 'http.url': req.url, 'http.status_code': 0 },
      };
      res.on('finish', () => {
        span.durationMicros = Math.max(1, nowUs() - start);
        span.tags['http.status_code'] = res.statusCode;
        if (res.statusCode >= 500) span.error = true;
        record(span);
      });
      als.run({ traceId, spanId }, () => listener(req, res));
    };
  }
  return origCreateServer.apply(http, args);
};

// ---- 出口：http/https.request ----
function patchClient(mod) {
  const origRequest = mod.request;
  mod.request = function (...args) {
    if (inExport) return origRequest.apply(mod, args);
    let o = args[0];
    let u = null;
    if (typeof o === 'string') { u = new URL(o); }
    else if (o instanceof URL) { u = o; }
    const cbIdx = args.findIndex((a) => typeof a === 'function');
    const cb = cbIdx >= 0 ? args[cbIdx] : null;
    const opts = u
      ? { protocol: u.protocol, hostname: u.hostname, port: u.port, path: u.pathname + u.search }
      : Object.assign({}, o);
    if (!u && args[1] && typeof args[1] === 'object') Object.assign(opts, args[1]);
    const headers = Object.assign({}, opts.headers || {});
    const ctx = als.getStore();
    const method = opts.method || 'GET';
    const host = (opts.hostname || opts.host || 'localhost') + (opts.port ? ':' + opts.port : '');
    const pathS = opts.path || '/';
    const start = nowUs();
    const span = {
      traceId: ctx ? ctx.traceId : id32(), spanId: id16(),
      parentId: ctx ? ctx.spanId : null,
      kind: 'EXIT', component: 'http-client',
      name: method + ' ' + host + pathS,
      startMicros: start, durationMicros: 0, error: false,
      tags: { 'http.method': method, 'http.url': host + pathS, 'http.status_code': 0 },
    };
    headers['traceparent'] = traceparent(span);
    opts.headers = headers;
    const callArgs = [opts];
    if (cb) {
      callArgs.push((res) => {
        span.tags['http.status_code'] = res.statusCode;
        if (res.statusCode >= 500) span.error = true;
        res.once('close', () => {
          span.durationMicros = Math.max(1, nowUs() - start);
          record(span);
        });
        cb(res);
      });
    }
    return origRequest.apply(mod, callArgs);
  };
  mod.get = function (...args) {
    const req = mod.request(...args);
    req.end();
    return req;
  };
}
patchClient(http);
patchClient(https);

// ---- 上报 ----
function post(path, obj) {
  if (inExport || ingestAuthorization === false) return;
  inExport = true;
  try {
    const gz = zlib.gzipSync(Buffer.from(JSON.stringify(obj)));
    const target = new URL(CONF.collector + path);
    const rawRequest = target.protocol === 'https:' ? rawHttpsRequest : rawHttpRequest;
    const req = rawRequest(target, {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
        'Content-Encoding': 'gzip',
        'X-Mini-Version': '1',
        'X-Mini-Encoding': 'gzip',
        ...(ingestAuthorization ? { Authorization: ingestAuthorization } : {}),
      },
    }, (res) => res.resume());
    req.on('error', (e) => console.error('[mininode] post', path, e.message));
    req.end(gz);
  } catch (e) {
    console.error('[mininode] post', path, e.message);
  } finally {
    inExport = false;
  }
}

function flushTraces() {
  if (!spans.length) return;
  const pending = spans.splice(0);
  const byTrace = {};
  for (const s of pending) (byTrace[s.traceId] = byTrace[s.traceId] || []).push(s);
  for (const tid of Object.keys(byTrace)) {
    const list = byTrace[tid];
    const root = list.find((s) => !s.parentId) || list[0];
    post('/v1/traces', {
      traceId: tid, service: CONF.service, instance: CONF.instance,
      rootSpanId: root.spanId, spans: list,
    });
  }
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
      { name: 'node.heap.used', type: 'gauge', value: mem.heapUsed, labels: {} },
      { name: 'node.heap.total', type: 'gauge', value: mem.heapTotal, labels: {} },
      { name: 'node.rss', type: 'gauge', value: mem.rss, labels: {} },
      { name: 'proc.cpu.percent', type: 'gauge', value: Math.round(((cpu.user + cpu.system) / 1000 / wall) * 1000) / 10, labels: {} },
    ],
  });
}

console.log('[mininode] agent loaded: service=%s instance=%s collector=%s',
  CONF.service, CONF.instance, CONF.collector);
post('/v1/processes', {
  service: CONF.service, instance: CONF.instance, language: 'nodejs',
  pid: process.pid, host: os.hostname(), user: os.userInfo().username || '',
  runtime: 'node ' + process.version, agentVersion: '0.1.0',
  startedAt: Date.now(), environment: process.env.MINI_ENV || 'local', vmOptions: null,
});
post('/v1/events', {
  service: CONF.service, instance: CONF.instance, language: 'nodejs',
  timestamp: Date.now(), type: 'agent-start', message: 'node agent loaded',
});
setInterval(() => {
  try { flushTraces(); metrics(); } catch (e) { console.error('[mininode] flush failed:', e.message); }
}, CONF.flushMs);
process.on('exit', () => { try { flushTraces(); } catch (e) { /* best effort */ } });
