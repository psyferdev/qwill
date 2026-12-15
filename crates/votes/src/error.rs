use thiserror::Error;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Error)]
pub enum Error {
    #[error("tree height {0} is outside 1..={max}", max = crate::MAX_HEIGHT)]
    InvalidHeight(u8),

    #[error("slot {requested} was already used or skipped (next usable slot is {next})")]
    SlotAlreadyUsed { requested: u32, next: u32 },

    #[error("slot {slot} is beyond this key's {capacity} slots")]
    SlotOutOfRange { slot: u32, capacity: u32 },

    #[error("signature is for slot {got}, expected slot {expected}")]
    WrongSlot { expected: u32, got: u32 },

    #[error("malformed key, signature or state encoding")]
    Malformed,

    #[error("signature verification failed")]
    BadSignature,

    /// The saved secret state does not belong to the saved public material:
    /// a corrupted, mismatched or tampered-with state file.
    #[error("saved secret state does not match the public key")]
    StateMismatch,

    /// The key directory was made on another machine. Running a copied key
    /// can sign a slot twice, which lets anyone forge its votes.
    #[error("this vote key was made on another machine; never copy a vote key, make a new one here (`qwill rotate`)")]
    KeyMoved,

    #[error("operating system random number generator failed")]
    Random,

    #[error("could not persist key state: {0}")]
    Persist(#[from] std::io::Error),
}
