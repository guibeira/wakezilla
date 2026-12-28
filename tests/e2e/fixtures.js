const { test: base, expect } = require('@playwright/test');
const { spawn } = require('node:child_process');
const { once } = require('node:events');
const fs = require('node:fs');
const path = require('node:path');
const readline = require('node:readline');

const test = base.extend({
  scenario: ['services', { option: true }],
  app: async ({ scenario }, use, testInfo) => {
    const output = testInfo.outputPath('app');
    fs.mkdirSync(output, { recursive: true });
    const log = fs.createWriteStream(path.join(output, 'fixture.log'));
    const args = ['-B', path.join(__dirname, 'fixtures/server.py'), '--output', output];
    if (scenario !== 'services') args.push(`--${scenario}`);
    const server = spawn('python3', args, { stdio: ['ignore', 'pipe', 'pipe'] });
    server.stderr.pipe(log);
    const lines = readline.createInterface({ input: server.stdout });
    let timer;
    try {
      const ready = await new Promise((resolve, reject) => {
        timer = setTimeout(() => reject(new Error('Fixture startup timed out; see fixture.log')), 20_000);
        server.once('error', reject);
        server.once('exit', code => reject(new Error(`Fixture exited with code ${code}; see fixture.log`)));
        lines.on('line', line => {
          log.write(`${line}\n`);
          try { resolve(JSON.parse(line)); } catch { /* Ignore non-JSON startup output. */ }
        });
      });
      clearTimeout(timer);
      await use({ base: ready.url, fixture: JSON.parse(fs.readFileSync(ready.metadata, 'utf8')) });
    } finally {
      clearTimeout(timer);
      if (server.exitCode === null && server.signalCode === null) {
        const exited = once(server, 'exit');
        server.kill('SIGTERM');
        const force = setTimeout(() => server.kill('SIGKILL'), 8_000);
        await exited;
        clearTimeout(force);
      }
      lines.close();
      log.end();
    }
  },
});

module.exports = { test, expect };
