// @qwill/sdk: Qwill from JavaScript.
//
//   import { QwillClient, QwillWallet } from '@qwill/sdk'
//   const client = new QwillClient('https://node.example')
//   const wallet = QwillWallet.fromSeed(seed, client)
//   await wallet.transfer('0x…', '1.5')
//
// The encodings and signing come from snap/src/qwill.ts, which tests pin
// byte for byte against the Rust chain (crates/chain/tests/snap.rs).

export * from '../../snap/src/qwill.ts';
export * from './client.ts';
