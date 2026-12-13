'use strict';
// Local HTTP fixture for check-polyglot-buffer.py. Inject the probe via node -r.
const http = require('http');
const upstream = process.argv[2];
const pool = new http.Agent({ keepAlive: true, maxSockets: 2 });

function relay(path) {
  return new Promise((resolve, reject) => {
    const opts = { agent: pool, headers: { 'X-Fixture': 'present' } };
    http.get(upstream + path, opts, res => {
      let body = '';
      res.on('data', chunk => { body += chunk; });
      res.once('end', () => resolve(body));
    }).once('error', reject);
  });
}

http.createServer(async (req, res) => {
  const route = req.url.split('?')[0];
  let body = 'ok';
  if (route === '/slow') await new Promise(resolve => setTimeout(resolve, 300));
  if (route === '/error') res.statusCode = 500;
  if (route === '/relay') body = await relay('/echo');
  if (route === '/many' || route === '/wide') {
    for (let i = 0; i < 100; i++) await relay('/echo?' + (route === '/wide' ? 'x'.repeat(1600) : i));
    body = '100';
  }
  res.end(body);
}).listen(0, '127.0.0.1', function () { console.log('PORT', this.address().port); });
