#!/usr/bin/env node
'use strict';

const { spawn } = require('node:child_process');
const { existsSync } = require('node:fs');
const { constants } = require('node:os');
const path = require('node:path');
const targets = require('./targets.js');

const target = targets[`${process.platform}-${process.arch}`];
if (!target) {
  console.error(`okeanos: unsupported platform ${process.platform}-${process.arch}; see https://github.com/edu-diez/okeanos#install`);
  process.exit(1);
}

let packageDir;
try {
  packageDir = path.dirname(require.resolve(`${target.package}/package.json`));
} catch (error) {
  if (error.code !== 'MODULE_NOT_FOUND') throw error;
}

const binary = packageDir && path.join(
  packageDir, 'bin', process.platform === 'win32' ? 'okeanos.exe' : 'okeanos',
);
if (!binary || !existsSync(binary)) {
  console.error(`okeanos: ${target.package} is missing. Reinstall with optional dependencies enabled: npm install -g okeanos`);
  process.exit(1);
}

const child = spawn(binary, process.argv.slice(2), { stdio: 'inherit' });
child.on('error', (error) => {
  console.error(`okeanos: unable to start the native binary: ${error.message}`);
  process.exit(1);
});

for (const signal of ['SIGINT', 'SIGTERM', 'SIGHUP']) {
  process.on(signal, () => {
    // On Windows Ctrl+C already reaches the child; kill would force-terminate it.
    if (process.platform !== 'win32' || signal !== 'SIGINT') {
      child.kill(signal);
    }
  });
}

child.on('exit', (code, signal) => {
  if (!signal) {
    process.exitCode = code ?? 1;
    return;
  }
  process.exitCode = 128 + (constants.signals[signal] ?? 0);
  process.removeAllListeners(signal);
  try {
    process.kill(process.pid, signal);
  } catch {
    // Keep the conventional nonzero exit code if the signal cannot be re-raised.
  }
});
