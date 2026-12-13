'use strict';
// Exercise global fetch with both Request and URL inputs and a streaming response.
const assert = require('node:assert/strict');
const http = require('node:http');
const base = process.argv[2];

http.createServer(async (req, res) => {
  try {
    if (req.url === '/abort') {
      const controller = new AbortController();
      const reason = new Error('cancel');
      controller.abort(reason);
      await assert.rejects(fetch(base + '/unused', { signal: controller.signal }), err => err === reason);
      res.writeHead(502).end('cancelled');
      return;
    }
    const path = req.url + '?key=NEVER_COLLECT';
    const headers = Object.freeze({ 'x-fixture': 'present', TraceParent: 'replace-me' });
    let reply;
    if (req.url.startsWith('/relay/')) {
      const input = new Request(base + path, { method: 'POST', headers, body: 'payload-' + req.url });
      reply = await fetch(input);
      assert.equal(input.headers.get('traceparent'), 'replace-me');
    } else {
      const options = Object.freeze({ headers: new Headers(headers) });
      reply = await fetch(new URL(path, base), options);
      assert.equal(options.headers.get('traceparent'), 'replace-me');
    }
    res.writeHead(reply.status);
    for await (const part of reply.body) res.write(part);
    res.end();
  } catch (err) {
    console.error(err);
    res.destroy();
  }
}).listen(0, '127.0.0.1', function () { console.log('PORT', this.address().port); });
