//! Any bytes: decoding never panics, and what decodes re-encodes to the same
//! bytes (one encoding per transaction, so ids can't be malleated).
#![no_main]
use libfuzzer_sys::fuzz_target;
use qwill_chain::Tx;

fuzz_target!(|data: &[u8]| {
    if let Ok(tx) = Tx::decode(data) {
        assert_eq!(tx.encode(), data, "non-canonical encoding accepted");
        if let Tx::Signed(signed) = &tx {
            // Signature checks must fail cleanly on garbage, never panic.
            let chain = qwill_chain::ChainId::new(qwill_chain::Network::Testnet, [7; 32]);
            let _ = signed.sender(chain);
        }
    }
});
