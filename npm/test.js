'use strict';

const assert = require('node:assert/strict');
const { spawn, spawnSync } = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const test = require('node:test');

const root = path.join(__dirname, '..');
const launcher = path.join(__dirname, 'cli.js');
const targets = require('./targets.js');
const { version, optionalDependencies } = require('../package.json');

function launcherFixture(t, includeBinary) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'okeanos-npm-test-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const fixture = path.join(dir, 'cli.js');
  fs.copyFileSync(launcher, fixture);
  fs.copyFileSync(path.join(__dirname, 'targets.js'), path.join(dir, 'targets.js'));
  if (includeBinary) {
    const target = targets[`${process.platform}-${process.arch}`];
    assert.ok(target, 'test host has a supported platform');
    const packageDir = path.join(dir, 'node_modules', target.package);
    const binDir = path.join(packageDir, 'bin');
    fs.mkdirSync(binDir, { recursive: true });
    fs.writeFileSync(path.join(packageDir, 'package.json'), JSON.stringify({ name: target.package, version }));
    const binary = path.join(binDir, process.platform === 'win32' ? 'okeanos.exe' : 'okeanos');
    fs.copyFileSync(process.execPath, binary);
    fs.chmodSync(binary, 0o755);
  }
  return fixture;
}

test('npm, Cargo and platform dependency versions match', () => {
  const cargo = fs.readFileSync(path.join(root, 'Cargo.toml'), 'utf8');
  const match = cargo.match(/^\[package\][\s\S]*?^version\s*=\s*"([^"]+)"/m);
  assert.ok(match, 'Cargo.toml has a package version');
  assert.equal(version, match[1]);
  assert.deepEqual(
    Object.keys(optionalDependencies).sort(),
    Object.values(targets).map((target) => target.package).sort(),
  );
  for (const dependencyVersion of Object.values(optionalDependencies)) {
    assert.equal(dependencyVersion, version);
  }
});

test('prepares a package for each release platform', { skip: process.platform === 'win32' }, (t) => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'okeanos-npm-packages-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const assets = path.join(dir, 'assets');
  const output = path.join(dir, 'packages');
  const tools = path.join(dir, 'tools');
  fs.mkdirSync(assets);
  fs.mkdirSync(tools);
  for (const tool of ['tar', 'unzip']) {
    fs.writeFileSync(path.join(tools, tool), "#!/bin/sh\nprintf '#!/bin/sh\\necho fixture \"$@\"\\n'\n", { mode: 0o755 });
  }
  for (const [platform, target] of Object.entries(targets)) {
    const extension = platform.startsWith('win32-') ? '.zip' : '.tar.gz';
    fs.writeFileSync(path.join(assets, `okeanos-${target.target}${extension}`), '');
  }
  const result = spawnSync(process.execPath, [path.join(__dirname, 'prepare.js'), assets, output], {
    encoding: 'utf8',
    env: { ...process.env, PATH: `${tools}${path.delimiter}${process.env.PATH}` },
  });
  assert.equal(result.status, 0, result.stderr);
  for (const [platform, target] of Object.entries(targets)) {
    const [platformOs, cpu] = platform.split('-');
    const directory = path.join(output, target.package);
    const manifest = JSON.parse(fs.readFileSync(path.join(directory, 'package.json'), 'utf8'));
    assert.equal(manifest.name, target.package);
    assert.equal(manifest.version, version);
    assert.deepEqual(manifest.os, [platformOs]);
    assert.deepEqual(manifest.cpu, [cpu]);
    const binary = path.join(directory, 'bin', platformOs === 'win32' ? 'okeanos.exe' : 'okeanos');
    assert.equal(fs.readFileSync(binary, 'utf8'), '#!/bin/sh\necho fixture "$@"\n');
    assert.notEqual(fs.statSync(binary).mode & 0o111, 0);
  }

  const host = targets[`${process.platform}-${process.arch}`];
  assert.ok(host, 'test host has a supported platform');
  const tarballs = path.join(dir, 'tarballs');
  const source = path.join(dir, 'source');
  const prefix = path.join(dir, 'global');
  fs.mkdirSync(tarballs);
  fs.mkdirSync(path.join(source, 'npm'), { recursive: true });
  fs.copyFileSync(launcher, path.join(source, 'npm', 'cli.js'));
  fs.copyFileSync(path.join(__dirname, 'targets.js'), path.join(source, 'npm', 'targets.js'));
  const npmEnv = {
    ...process.env,
    npm_config_cache: path.join(dir, 'cache'),
    npm_config_userconfig: path.join(dir, 'empty-npmrc'),
  };
  function runNpm(args) {
    const command = spawnSync('npm', args, { encoding: 'utf8', env: npmEnv });
    assert.equal(command.status, 0, command.stderr);
  }
  runNpm(['pack', path.join(output, host.package), '--ignore-scripts', '--pack-destination', tarballs, '--silent']);
  const manifest = JSON.parse(fs.readFileSync(path.join(root, 'package.json'), 'utf8'));
  manifest.optionalDependencies = { [host.package]: `file:${path.join(tarballs, `${host.package}-${version}.tgz`)}` };
  fs.writeFileSync(path.join(source, 'package.json'), JSON.stringify(manifest));
  runNpm(['pack', source, '--ignore-scripts', '--pack-destination', tarballs, '--silent']);
  runNpm([
    'install', '--global', path.join(tarballs, `okeanos-${version}.tgz`),
    '--prefix', prefix, '--ignore-scripts', '--offline', '--no-audit', '--no-fund',
  ]);
  const installed = spawnSync(path.join(prefix, 'bin', 'okeanos'), ['--version'], { encoding: 'utf8', env: npmEnv });
  assert.equal(installed.status, 0, installed.stderr);
  assert.equal(installed.stdout, 'fixture --version\n');
});

test('publishing can resume safely after a partial release', { skip: process.platform === 'win32' }, (t) => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'okeanos-npm-publish-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const npm = `#!/bin/sh
case "$1" in
  pack)
    while [ "$#" -gt 0 ]; do
      if [ "$1" = "--pack-destination" ]; then destination="$2"; break; fi
      shift
    done
    printf 'archive' > "$destination/fixture-1.0.0.tgz"
    if [ "$TEST_PACK_FORMAT" = "array" ]; then
      printf '[{"name":"fixture","version":"1.0.0","filename":"fixture-1.0.0.tgz","integrity":"sha512-fixture"}]'
    else
      printf '{"fixture":{"name":"fixture","version":"1.0.0","filename":"fixture-1.0.0.tgz","integrity":"sha512-fixture"}}'
    fi
    ;;
  view)
    case "$TEST_REMOTE" in
      missing) exit 1 ;;
      matching) printf '["sha512-fixture"]' ;;
      different) printf '"sha512-other"' ;;
    esac
    ;;
  publish) printf 'published\\n' >> "$TEST_PUBLISH_LOG" ;;
esac
`;
  fs.writeFileSync(path.join(dir, 'npm'), npm, { mode: 0o755 });
  const log = path.join(dir, 'published');
  for (const [remote, format, expectedStatus] of [
    ['missing', 'array', 0],
    ['matching', 'object', 0],
    ['different', 'object', 1],
  ]) {
    const result = spawnSync('sh', [path.join(__dirname, 'publish.sh'), '.'], {
      encoding: 'utf8',
      env: {
        ...process.env,
        PATH: `${dir}${path.delimiter}${process.env.PATH}`,
        NODE_AUTH_TOKEN: 'test-token',
        TEST_REMOTE: remote,
        TEST_PACK_FORMAT: format,
        TEST_PUBLISH_LOG: log,
      },
    });
    assert.equal(result.status, expectedStatus, result.stderr);
    if (remote === 'different') assert.match(result.stderr, /different contents/);
  }
  assert.equal(fs.readFileSync(log, 'utf8'), 'published\n');
});

test('launcher forwards arguments, streams and the native exit code', (t) => {
  const fixture = launcherFixture(t, true);
  const program = `
    let input = '';
    process.stdin.setEncoding('utf8');
    process.stdin.on('data', (chunk) => { input += chunk; });
    process.stdin.on('end', () => {
      process.stdout.write(JSON.stringify({ args: process.argv.slice(1), input }));
      process.stderr.write('native stderr');
      process.exit(23);
    });
  `;
  const result = spawnSync(process.execPath, [fixture, '-e', program, '--', 'with spaces', '--flag'], {
    input: 'native stdin',
    encoding: 'utf8',
  });
  assert.equal(result.status, 23, result.stderr);
  assert.deepEqual(JSON.parse(result.stdout), { args: ['with spaces', '--flag'], input: 'native stdin' });
  assert.equal(result.stderr, 'native stderr');
});

test('launcher explains how to recover from a missing platform package', (t) => {
  const fixture = launcherFixture(t, false);
  const result = spawnSync(process.execPath, [fixture], { encoding: 'utf8' });
  assert.equal(result.status, 1);
  assert.match(result.stderr, /missing.*optional dependencies enabled/);
});

test('launcher reports unsupported platforms', () => {
  const program = `
    Object.defineProperty(process, 'platform', { value: 'freebsd' });
    require(${JSON.stringify(launcher)});
  `;
  const result = spawnSync(process.execPath, ['-e', program], { encoding: 'utf8' });
  assert.equal(result.status, 1);
  assert.match(result.stderr, /unsupported platform freebsd/);
});

test('launcher forwards termination to the native process', { skip: process.platform === 'win32' }, async (t) => {
  const fixture = launcherFixture(t, true);
  const program = `
    process.on('SIGTERM', () => { process.stdout.write('stopped\\n'); process.exit(37); });
    process.stdout.write('ready\\n');
    setTimeout(() => process.exit(99), 15000);
    setInterval(() => {}, 1000);
  `;
  const child = spawn(process.execPath, [fixture, '-e', program], { stdio: ['ignore', 'pipe', 'pipe'] });
  t.after(() => {
    if (child.exitCode === null && child.signalCode === null) child.kill('SIGTERM');
  });
  let output = '';
  const closed = new Promise((resolve) => child.once('close', (code, signal) => resolve({ code, signal })));
  await new Promise((resolve, reject) => {
    const timeout = setTimeout(() => reject(new Error('native process did not start')), 10000);
    child.once('error', reject);
    child.stdout.on('data', (chunk) => {
      output += chunk;
      if (output.includes('ready\n')) {
        clearTimeout(timeout);
        resolve();
      }
    });
  });
  child.kill('SIGTERM');
  const result = await closed;
  assert.equal(result.code, 37);
  assert.match(output, /stopped/);
});
