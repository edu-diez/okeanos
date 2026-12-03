'use strict';

const { spawnSync } = require('node:child_process');
const fs = require('node:fs');
const path = require('node:path');
const targets = require('./targets.js');
const packageInfo = require('../package.json');

function prepare(assetsDir, outputDir) {
  for (const [platform, target] of Object.entries(targets)) {
    if (packageInfo.optionalDependencies[target.package] !== packageInfo.version) {
      throw new Error(`${target.package} must be pinned to ${packageInfo.version}`);
    }

    const [os, cpu] = platform.split('-');
    const binary = os === 'win32' ? 'okeanos.exe' : 'okeanos';
    const archiveName = `okeanos-${target.target}`;
    const archive = path.join(assetsDir, `${archiveName}${os === 'win32' ? '.zip' : '.tar.gz'}`);
    if (!fs.existsSync(archive)) throw new Error(`release artifact not found: ${archive}`);

    const directory = path.join(outputDir, target.package);
    const binDir = path.join(directory, 'bin');
    fs.mkdirSync(binDir, { recursive: true });
    const executable = path.join(binDir, binary);
    const fd = fs.openSync(executable, 'w', 0o755);
    let result;
    try {
      result = os === 'win32'
        ? spawnSync('unzip', ['-p', archive, `${archiveName}/${binary}`], { stdio: ['ignore', fd, 'inherit'] })
        : spawnSync('tar', ['-xOzf', archive, `${archiveName}/${binary}`], { stdio: ['ignore', fd, 'inherit'] });
    } finally {
      fs.closeSync(fd);
    }
    if (result.error) throw result.error;
    if (result.status !== 0 || fs.statSync(executable).size === 0) {
      throw new Error(`could not extract ${binary} from ${archive}`);
    }
    fs.chmodSync(executable, 0o755);
    fs.copyFileSync(path.join(__dirname, '..', 'LICENSE'), path.join(directory, 'LICENSE'));
    fs.writeFileSync(path.join(directory, 'package.json'), `${JSON.stringify({
      name: target.package,
      version: packageInfo.version,
      description: `Platform binary for ${packageInfo.name}`,
      license: packageInfo.license,
      repository: packageInfo.repository,
      os: [os],
      cpu: [cpu],
      files: ['bin'],
    }, null, 2)}\n`);
  }
}

if (process.argv.length !== 4) {
  console.error('Usage: node npm/prepare.js <release-assets> <output-directory>');
  process.exitCode = 1;
} else {
  try {
    prepare(path.resolve(process.argv[2]), path.resolve(process.argv[3]));
  } catch (error) {
    console.error(`okeanos: ${error.message}`);
    process.exitCode = 1;
  }
}
