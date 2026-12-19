// The declarations tsc writes keep `.ts` in relative imports; packages ship
// `.js` names, so rewrite them.
import fs from 'node:fs';
import path from 'node:path';

const walk = (dir) => {
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const file = path.join(dir, entry.name);
    if (entry.isDirectory()) walk(file);
    else if (file.endsWith('.d.ts')) {
      const text = fs.readFileSync(file, 'utf8');
      fs.writeFileSync(file, text.replace(/(from '\.[^']*)\.ts'/g, "$1.js'"));
    }
  }
};
walk('dist/types');
