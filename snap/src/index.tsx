// The Snap's entry point: two requests a website can make, and the one
// confirmation screen that stands between a website and a signature.
//
//   qwill_getAddress     -> { address, publicKey, scheme }
//   qwill_signTransfer   { network, genesis, nonce, to, amount, coin? }
//                        -> { tx, sender }       (after the user approves)
//
// Dev notes:
// - **The key is never stored and never leaves.** It is derived on demand
//   from `snap_getEntropy`, which MetaMask computes from the user's secret
//   recovery phrase and THIS Snap's id. The same phrase and Snap id always
//   give the same Qwill address; a different Snap id (for example a `local:`
//   development copy and the published `npm:` one) gives a different one.
// - **Every signature needs a click.** The Snap builds the transaction
//   itself from checked fields, shows all of it, and signs only after
//   approval. It never signs bytes a website hands it.
// - The Snap does not send anything. The website takes the signed
//   transaction and submits it to a node (`POST /api/submit`).
// - Any website can ask (`endowment:rpc` with `dapps`), but MetaMask only
//   lets a site call a Snap after the user has connected that site to it,
//   and the confirmation names the site that asked.

import type { OnRpcRequestHandler } from '@metamask/snaps-sdk';
import {
  InvalidParamsError,
  MethodNotFoundError,
  UserRejectedRequestError,
} from '@metamask/snaps-sdk';
import { Bold, Box, Copyable, Divider, Heading, Row, Text } from '@metamask/snaps-sdk/jsx';
import { bytesToHex, hexToBytes } from '@noble/hashes/utils.js';

import {
  COINS,
  TRANSFER_FEE,
  formatAmount,
  identityFromSeed,
  parseTransferParams,
  signTransfer,
  type Identity,
  type TransferRequest,
} from './qwill.ts';

/** Changing this changes every user's address. Never change it. */
const ENTROPY_SALT = 'qwill/identity/v0';

async function identity(): Promise<Identity> {
  const entropy = await snap.request({
    method: 'snap_getEntropy',
    params: { version: 1, salt: ENTROPY_SALT },
  });
  return identityFromSeed(hexToBytes(entropy.slice(2)));
}

async function confirm(origin: string, from: string, request: TransferRequest): Promise<boolean> {
  const coin = COINS[request.coin];
  const amount = `${formatAmount(request.amount, coin.decimals)} ${coin.symbol}`;
  const fee = `${formatAmount(TRANSFER_FEE, COINS.native.decimals)} ${COINS.native.symbol}`;
  const answer = await snap.request({
    method: 'snap_dialog',
    params: {
      type: 'confirmation',
      content: (
        <Box>
          <Heading>Send {amount}</Heading>
          <Text>
            <Bold>{origin}</Bold> asks you to sign a Qwill transaction.
          </Text>
          <Divider />
          <Row label="Network">
            <Text>
              {request.network === 'mainnet' ? 'MAINNET (real value)' : 'Testnet (play money)'}
            </Text>
          </Row>
          <Row label="Chain">
            <Text>{`${request.genesis.slice(0, 8)}…${request.genesis.slice(-4)}`}</Text>
          </Row>
          <Row label="Amount">
            <Text>{amount}</Text>
          </Row>
          <Row label="Network fee">
            <Text>{fee}</Text>
          </Row>
          <Row label="Transaction number">
            <Text>{request.nonce.toString()}</Text>
          </Row>
          <Text>To</Text>
          <Copyable value={request.to} />
          <Text>From (you)</Text>
          <Copyable value={from} />
          <Divider />
          <Text>
            This signs with a post-quantum key made from your secret recovery phrase. Signing sends
            nothing: the site must hand the signed transaction to a Qwill node.
          </Text>
        </Box>
      ),
    },
  });
  return answer === true;
}

export const onRpcRequest: OnRpcRequestHandler = async ({ origin, request }) => {
  switch (request.method) {
    case 'qwill_getAddress': {
      const { address, publicKey } = await identity();
      return {
        address,
        publicKey: `0x${bytesToHex(publicKey)}`,
        scheme: 'ML-DSA-44',
      };
    }

    case 'qwill_signTransfer': {
      let transfer: TransferRequest;
      try {
        transfer = parseTransferParams(request.params);
      } catch (error) {
        throw new InvalidParamsError(error instanceof Error ? error.message : 'bad parameters');
      }
      const me = await identity();
      if (!(await confirm(origin, me.address, transfer))) {
        throw new UserRejectedRequestError();
      }
      return signTransfer(me, transfer);
    }

    default:
      throw new MethodNotFoundError({ method: request.method });
  }
};
