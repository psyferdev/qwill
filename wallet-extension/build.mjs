// Builds the unpacked extension into dist/: load it at chrome://extensions
// (Developer mode, "Load unpacked"), or zip dist/ for the Chrome Web Store.
import { build } from 'esbuild';
import { cpSync, rmSync, mkdirSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { dirname, join } from 'node:path';

const here = dirname(fileURLToPath(import.meta.url));
const dist = join(here, 'dist');
rmSync(dist, { recursive: true, force: true });
mkdirSync(dist, { recursive: true });
cpSync(join(here, 'static'), dist, { recursive: true });
const common = {
  outdir: dist,
  bundle: true,
  target: 'chrome111',
  minify: true,
  legalComments: 'inline',
  // The core (snap/src/qwill.ts) imports the noble libraries: use ours.
  nodePaths: [join(here, 'node_modules')],
};
const entries = (names) => names.map((n) => join(here, 'src', `${n}.ts`));
// Extension pages and the worker are modules...
await build({ ...common, entryPoints: entries(['background', 'popup', 'approve']), format: 'esm' });
// ...content scripts are classic scripts: no import or export.
await build({ ...common, entryPoints: entries(['content', 'inpage']), format: 'iife' });
console.log('built dist/ (load it unpacked in chrome://extensions)');
