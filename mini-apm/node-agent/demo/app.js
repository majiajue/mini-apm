'use strict';
// Node 演示服务（8083）：入口在自身，出口调 demo-order（8081）。
require('../mininode.js');

const http = require('http');

const server = http.createServer((req, res) => {
  if (req.url.startsWith('/api/health')) {
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end('{"ok":true}');
    return;
  }
  if (req.url.startsWith('/api/node')) {
    http.get('http://127.0.0.1:8081/api/orders/1', (r) => {
      let b = '';
      r.on('data', (c) => { b += c; });
      r.on('end', () => {
        res.writeHead(200, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ via: 'demo-order', upstream: b.slice(0, 200) }));
      });
    }).on('error', (e) => {
      res.writeHead(502, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify({ error: e.message }));
    });
    return;
  }
  res.writeHead(404);
  res.end();
});

server.listen(8083, '127.0.0.1', () => {
  console.log('[node-demo] listening on http://127.0.0.1:8083/api/node');
});
