'use strict';

// HyperDX's API and OpAMP listeners omit the host. Scope this composition
// adapter to their two declared ports; other network behavior stays upstream.
const net = require('node:net');
const ports = new Set(['PORT', 'OPAMP_PORT'].map((name) => {
  const value = process.env[name];
  if (!/^[1-9][0-9]*$/.test(value || '') || Number(value) < 1024 || Number(value) > 65535) {
    throw new Error(`HyperDX native ${name} must be a valid TCP port`);
  }
  return Number(value);
}));
if (ports.size !== 2) throw new Error('HyperDX API and OpAMP ports must differ');

const upstreamListen = net.Server.prototype.listen;
net.Server.prototype.listen = function (...args) {
  const first = args[0];
  const port = typeof first === 'object' && first !== null ? first.port : first;
  if (ports.has(Number(port))) {
    if (typeof first === 'object') {
      args = [{ ...first, host: '127.0.0.1' }, ...args.slice(1)];
    } else if (typeof args[1] === 'string') {
      args = [first, '127.0.0.1', ...args.slice(2)];
    } else {
      args = [first, '127.0.0.1', ...args.slice(1)];
    }
  }
  return Reflect.apply(upstreamListen, this, args);
};
