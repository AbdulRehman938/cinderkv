// Runs the real node-redis and ioredis clients against our server, with their
// default settings and with RESP2 forced. Started by tests/node_clients.rs.
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { after, before, describe, test } from 'node:test';
import { Redis } from 'ioredis';
import { createClient, RESP_TYPES } from 'redis';

const PROGRAM = process.env.KV_SERVER;

async function startServer(port = 0) {
  const child = spawn(PROGRAM, ['--port', String(port)], { stdio: ['ignore', 'pipe', 'inherit'] });
  const [line] = await once(child.stdout, 'data');
  return {
    port: Number(String(line).trim().split(':').pop()),
    async stop() {
      const exit = once(child, 'exit');
      child.kill('SIGTERM');
      await exit;
    },
  };
}

const BINARY = Buffer.from([...Array(256).keys(), 13, 10, 0, 13, 10]);
const NOT_INT = /value is not an integer or out of range/;
const NO_EXPIRY = /EX and PX are not supported yet/;

// Each adapter gives both libraries the same small interface.
function nodeRedis(options) {
  return async (port) => {
    const client = createClient({ socket: { host: '127.0.0.1', port }, ...options });
    client.on('error', () => {}); // reconnecting reports the lost connection
    await client.connect();
    const binary = client.withTypeMapping({ [RESP_TYPES.BLOB_STRING]: Buffer });
    return {
      raw: client,
      set: (k, v) => client.set(k, v),
      setNx: (k, v) => client.set(k, v, { condition: 'NX' }),
      setXx: (k, v) => client.set(k, v, { condition: 'XX' }),
      setEx: (k, v) => client.set(k, v, { expiration: { type: 'EX', value: 10 } }),
      getBinary: (k) => binary.get(k),
      mget: (...keys) => client.mGet(keys),
      mset: (object) => client.mSet(object),
      del: (...keys) => client.del(keys),
      exists: (...keys) => client.exists(keys),
      call: (...args) => client.sendCommand(args),
      pipeline: (keys) => {
        const batch = client.multi();
        for (const key of keys) batch.set(key, `v-${key}`).get(key);
        return batch.execAsPipeline();
      },
      clientId: () => client.clientId(),
      setName: (name) => client.clientSetName(name),
      getName: () => client.clientGetName(),
      dbsize: () => client.dbSize(),
      flushdb: () => client.flushDb(),
      close: () => client.close(),
    };
  };
}

function ioRedis(options) {
  return async (port) => {
    const client = new Redis({ host: '127.0.0.1', port, ...options });
    client.on('error', () => {});
    return {
      raw: client,
      set: (k, v) => client.set(k, v),
      setNx: (k, v) => client.set(k, v, 'NX'),
      setXx: (k, v) => client.set(k, v, 'XX'),
      setEx: (k, v) => client.set(k, v, 'EX', 10),
      getBinary: (k) => client.getBuffer(k),
      mget: (...keys) => client.mget(...keys),
      mset: (object) => client.mset(object),
      del: (...keys) => client.del(...keys),
      exists: (...keys) => client.exists(...keys),
      call: (...args) => client.call(...args),
      pipeline: async (keys) => {
        const batch = client.pipeline();
        for (const key of keys) batch.set(key, `v-${key}`).get(key);
        return (await batch.exec()).map(([error, value]) => {
          if (error) throw error;
          return value;
        });
      },
      clientId: () => client.client('ID'),
      setName: (name) => client.client('SETNAME', name),
      getName: () => client.client('GETNAME'),
      dbsize: () => client.dbsize(),
      flushdb: () => client.flushdb(),
      close: () => client.quit(),
    };
  };
}

const CLIENTS = [
  ['node-redis 6.4.0, default settings', nodeRedis({}), 3],
  ['node-redis 6.4.0, RESP2', nodeRedis({ RESP: 2 }), 2],
  ['ioredis 6.2.0, default settings', ioRedis({}), 3],
  ['ioredis 6.2.0, RESP2', ioRedis({ protocol: 2 }), 2],
];

for (const [name, open, protocol] of CLIENTS) {
  describe(name, () => {
    let server;
    let db;
    before(async () => {
      server = await startServer();
      db = await open(server.port);
    });
    after(async () => {
      await db.close();
      await server.stop();
    });

    test('uses the expected protocol', async () => {
      const reply = await db.call('HELLO');
      const pairs = Array.isArray(reply)
        ? Object.fromEntries(reply.flatMap((v, i) => (i % 2 ? [] : [[v, reply[i + 1]]])))
        : reply instanceof Map ? Object.fromEntries(reply) : reply;
      assert.equal(pairs.proto, protocol);
    });

    test('ping and echo', async () => {
      assert.equal(await db.raw.ping(), 'PONG');
      assert.equal(await db.raw.echo('hello'), 'hello');
    });

    test('set, get, NX and XX', async () => {
      assert.equal(await db.raw.get('missing'), null);
      assert.equal(await db.setXx('k', 'x'), null);
      assert.equal(await db.set('k', 'one'), 'OK');
      assert.equal(await db.setNx('k', 'two'), null);
      assert.equal(await db.raw.get('k'), 'one');
      assert.equal(await db.setXx('k', 'three'), 'OK');
      assert.equal(await db.setNx('new', 'n'), 'OK');
      assert.equal(await db.raw.get('k'), 'three');
    });

    test('set with EX is refused, not ignored', async () => {
      await assert.rejects(db.setEx('temp', 'x'), NO_EXPIRY);
      assert.equal(await db.raw.get('temp'), null);
    });

    test('incr and decr', async () => {
      assert.equal(await db.raw.incr('n'), 1);
      assert.equal(await db.raw.incr('n'), 2);
      assert.equal(await db.raw.decr('n'), 1);
      await db.set('word', 'abc');
      await assert.rejects(db.raw.incr('word'), NOT_INT);
    });

    test('mset, mget, exists, del', async () => {
      assert.equal(await db.mset({ a: '1', b: '2' }), 'OK');
      assert.deepEqual(await db.mget('a', 'missing', 'b'), ['1', null, '2']);
      assert.equal(await db.exists('a', 'a', 'missing'), 2);
      assert.equal(await db.del('a', 'missing', 'b'), 2);
      assert.equal(await db.exists('a', 'b'), 0);
    });

    test('dbsize and flushdb', async () => {
      await db.set('x', '1');
      assert.ok((await db.dbsize()) > 0);
      assert.equal(await db.flushdb(), 'OK');
      assert.equal(await db.dbsize(), 0);
    });

    test('client, info and select', async () => {
      assert.equal(await db.getName(), null);
      assert.equal(await db.setName('tester'), 'OK');
      assert.equal(await db.getName(), 'tester');
      assert.ok((await db.clientId()) > 0);
      assert.match(await db.raw.info(), /^loading:0\r$/m);
      await db.raw.select(0); // node-redis returns nothing here, also with Redis
      assert.equal(await db.call('SELECT', '0'), 'OK');
    });

    test('binary, empty and large values', async () => {
      const large = Buffer.alloc(3_000_000, BINARY);
      for (const value of [BINARY, Buffer.alloc(0), large]) {
        assert.equal(await db.set('bin', value), 'OK');
        assert.ok(value.equals(await db.getBinary('bin')));
      }
      await db.set('text', 'سلام 👋');
      assert.equal(await db.raw.get('text'), 'سلام 👋');
    });

    test('pipelines and 5,000 requests at once', async () => {
      const keys = [...Array(500).keys()].map((n) => `p${n}`);
      const replies = await db.pipeline(keys);
      assert.deepEqual(replies, keys.flatMap((key) => ['OK', `v-${key}`]));

      const counts = await Promise.all([...Array(5000)].map(() => db.raw.incr('many')));
      assert.deepEqual(counts, [...Array(5000).keys()].map((n) => n + 1));
    });

    test('an error does not disturb its neighbours', async () => {
      const results = await Promise.allSettled([
        db.set('e', 'x'), db.raw.incr('e'), db.call('NOPE'), db.raw.get('e'),
      ]);
      assert.deepEqual(results.map((r) => r.status), ['fulfilled', 'rejected', 'rejected', 'fulfilled']);
      assert.equal(results[3].value, 'x');
    });

    test('reconnects after the server restarts', { timeout: 20_000 }, async () => {
      const { port } = server;
      await server.stop();
      server = await startServer(port);
      assert.equal(await db.set('again', 'yes'), 'OK');
      assert.equal(await db.raw.get('again'), 'yes');
      assert.equal(await db.raw.get('missing'), null);
    });
  });
}

describe('options used when connecting', () => {
  let server;
  before(async () => { server = await startServer(); });
  after(() => server.stop());

  test('a client name', async () => {
    for (const open of [nodeRedis({ name: 'app' }), ioRedis({ connectionName: 'app' })]) {
      const db = await open(server.port);
      assert.equal(await db.getName(), 'app');
      await db.close();
    }
  });

  test('a password is refused clearly', async () => {
    await assert.rejects(
      createClient({ url: `redis://:secret@127.0.0.1:${server.port}`, socket: { reconnectStrategy: false } })
        .on('error', () => {}).connect(),
      /AUTH is not supported/,
    );
    const client = new Redis({ port: server.port, host: '127.0.0.1', password: 'secret', retryStrategy: null });
    const [error] = await once(client, 'error');
    assert.match(String(error), /AUTH is not supported/);
    client.disconnect();
  });
});
