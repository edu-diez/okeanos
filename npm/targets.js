'use strict';

module.exports = {
  'linux-x64': { package: 'okeanos-linux-x64', target: 'x86_64-unknown-linux-musl' },
  'linux-arm64': { package: 'okeanos-linux-arm64', target: 'aarch64-unknown-linux-musl' },
  'darwin-x64': { package: 'okeanos-darwin-x64', target: 'x86_64-apple-darwin' },
  'darwin-arm64': { package: 'okeanos-darwin-arm64', target: 'aarch64-apple-darwin' },
  'win32-x64': { package: 'okeanos-win32-x64', target: 'x86_64-pc-windows-msvc' },
};
