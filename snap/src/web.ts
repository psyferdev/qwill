// The browser wallet's entry point: what crates/qwill/web/wallet.js imports.
// `npm run build:web` bundles this (with the noble libraries) into
// crates/qwill/web/vendor/qwill-core.js. Edit qwill.ts, not the bundle.

export {
  COINS,
  NETWORKS,
  SPACE_METHOD,
  ContractInput,
  addressOf,
  encodeCallBody,
  encodeDeployBody,
  encodeTransferBody,
  formatAmount,
  identityFromSeed,
  MEDIA_CID_PREFIX,
  MEDIA_METHOD,
  mediaAddInput,
  encodeCallWithBody,
  signContractMessage,
  parseAmount,
  signBody,
  spaceCreateInput,
  spaceSetInput,
  spaceUpdateInput,
  STREAM_METHOD,
  streamLikeInput,
  streamNameInput,
  streamPostInput,
  streamProfileInput,
  txId,
} from './qwill.ts';
export { bytesToHex, hexToBytes, utf8ToBytes } from '@noble/hashes/utils.js';
