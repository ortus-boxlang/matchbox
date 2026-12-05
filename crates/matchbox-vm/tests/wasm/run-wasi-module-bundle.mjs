// Runs a WASI program with the module bundles of <work>/mods available, as MatchBox's WASI runner expects:
// node run-wasi-module-bundle.mjs <runner.wasm> <work dir>   (the program is <work>/app.bxb)
import { WASI } from 'node:wasi';
import { readFile } from 'node:fs/promises';

const [runner, work] = process.argv.slice(2);
const wasi = new WASI({
  version: 'preview1',
  args: ['app'],
  env: { MATCHBOX_MODULES_HOME: '/mods' },
  preopens: { '/': work, '/mods': `${work}/mods` },
  returnOnExit: true,
});
const instance = await WebAssembly.instantiate(await WebAssembly.compile(await readFile(runner)), wasi.getImportObject());
process.exitCode = wasi.start(instance);
