import type { SnapConfig } from '@metamask/snaps-cli';
import { resolve } from 'path';

// `npm run serve` serves the built Snap at http://localhost:8081, which is
// the id the Qwill front end connects to while developing (`local:` ids work
// in MetaMask Flask only). See README.md.
const config: SnapConfig = {
  input: resolve(__dirname, 'src/index.tsx'),
  server: { port: 8081 },
  // The only `Buffer` mention is a guarded type check inside @noble/curves'
  // helpers; this Snap never uses Buffer, so the warning is silenced.
  stats: { buffer: false },
};

export default config;
