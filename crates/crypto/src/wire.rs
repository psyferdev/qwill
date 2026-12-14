//! Wire format: `[ scheme id: 1 byte ][ public key ][ signature ]`.

use crate::error::{Error, Result};
use crate::scheme::Scheme;
use crate::scheme_by_id;

/// Serializes a public key and signature, tagged with the scheme id.
pub fn encode(scheme: &dyn Scheme, pk: &[u8], sig: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(1 + pk.len() + sig.len());
    out.push(scheme.id());
    out.extend_from_slice(pk);
    out.extend_from_slice(sig);
    out
}

/// Splits `wire` into `(scheme, public key, signature)`, checking lengths.
pub fn parse(wire: &[u8]) -> Result<(&'static dyn Scheme, &[u8], &[u8])> {
    let (&id, rest) = wire.split_first().ok_or(Error::BadLength {
        expected: 1,
        got: 0,
    })?;

    let scheme = scheme_by_id(id)?;
    let expected = scheme.pk_len() + scheme.sig_len();
    if rest.len() != expected {
        return Err(Error::BadLength {
            expected,
            got: rest.len(),
        });
    }

    let (pk, sig) = rest.split_at(scheme.pk_len());
    Ok((scheme, pk, sig))
}

/// Parses `wire` and verifies it over `msg`. Returns the scheme that signed.
pub fn verify(msg: &[u8], wire: &[u8]) -> Result<&'static dyn Scheme> {
    let (scheme, pk, sig) = parse(wire)?;
    scheme.verify(pk, msg, sig)?;
    Ok(scheme)
}
