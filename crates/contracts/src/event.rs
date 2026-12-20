//! Events: the log a contract leaves behind for wallets and explorers.
//!
//! Dev notes:
//! - Events are NOT state. A contract cannot read them back; they exist so the
//!   outside world can follow what happened without replaying storage.
//! - A failed call emits nothing: `State::call` drops its events along with
//!   its writes.
//! - `Address::ZERO` stands for "nobody", as in Solidity. A `Transfer` from
//!   zero is a mint; a `Transfer` to zero is a burn.
//! - One enum for the whole library keeps every possible event visible in
//!   one file. Add your own contract's events at the bottom.
//! - Events have a byte encoding (`encode` / `decode`) because a VM contract
//!   sends them to the VM as bytes. The tag numbers below are part of that
//!   format: **never renumber one, only add new ones at the end.**

use crate::abi::{Reader, Writer};
use crate::error::{Error, Result};
#[allow(unused_imports)]
use crate::prelude::*;
use crate::types::{Address, Amount, Role};

// ── Wire tags (never renumber) ──────────────────────────────────────────
const OWNERSHIP_TRANSFERRED: u8 = 0;
const ROLE_GRANTED: u8 = 1;
const ROLE_REVOKED: u8 = 2;
const PAUSED: u8 = 3;
const UNPAUSED: u8 = 4;
const TRANSFER: u8 = 5;
const APPROVAL: u8 = 6;
const SPACE_CREATED: u8 = 7;
const NAME_CLAIMED: u8 = 8;
const POSTED: u8 = 9;
const MEDIA_ADDED: u8 = 10;
const LOG: u8 = 11;
const NFT_TRANSFER: u8 = 12;
const NFT_APPROVAL: u8 = 13;
const APPROVAL_FOR_ALL: u8 = 14;
const EDITION_TRANSFER: u8 = 15;
const URI_SET: u8 = 16;

/// Most topics on one `Log` (like Ethereum's LOG0..LOG4).
pub const MAX_TOPICS: usize = 4;
/// Most bytes of data on one `Log`.
pub const MAX_LOG_DATA: usize = 768;
/// The most events one transaction can keep, across all its calls.
pub const MAX_EVENTS_PER_TX: usize = 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    // ── Ownable ─────────────────────────────────────────────────────────
    OwnershipTransferred {
        previous: Address,
        new: Address,
    },

    // ── AccessControl ───────────────────────────────────────────────────
    RoleGranted {
        role: Role,
        account: Address,
        sender: Address,
    },
    RoleRevoked {
        role: Role,
        account: Address,
        sender: Address,
    },

    // ── Pausable ────────────────────────────────────────────────────────
    Paused {
        account: Address,
    },
    Unpaused {
        account: Address,
    },

    // ── Token ───────────────────────────────────────────────────────────
    Transfer {
        from: Address,
        to: Address,
        amount: Amount,
    },
    Approval {
        owner: Address,
        spender: Address,
        amount: Amount,
    },

    // ── Spaces ──────────────────────────────────────────────────────────
    /// A new space exists. `id` is its number; its page is at `/spaces/<id>/`.
    SpaceCreated {
        id: u64,
        owner: Address,
    },

    // ── Streams ─────────────────────────────────────────────────────────
    /// An account took its name (read it with `NAME_OF`).
    NameClaimed {
        owner: Address,
    },
    /// A new post; `reply_to` is 0 when it is not a reply.
    Posted {
        id: u64,
        author: Address,
        reply_to: u64,
    },

    // ── Media ───────────────────────────────────────────────────────────
    /// A file was paid for (read it back with `INFO`).
    MediaAdded {
        owner: Address,
        size: u64,
    },

    // ── Collections (`nft.rs`, `editions.rs`) ───────────────────────────────
    /// A one-of-a-kind token moved (ERC-721 `Transfer`). From zero is a mint,
    /// to zero a burn.
    NftTransfer {
        from: Address,
        to: Address,
        id: u64,
    },
    /// `approved` may move token `id` once (ERC-721 `Approval`); zero clears it.
    NftApproval {
        owner: Address,
        approved: Address,
        id: u64,
    },
    /// `operator` may move all of `owner`'s tokens in this collection, or no
    /// longer may (ERC-721 and ERC-1155 `ApprovalForAll`).
    ApprovalForAll {
        owner: Address,
        operator: Address,
        approved: bool,
    },
    /// `amount` copies of edition `id` moved (ERC-1155 `TransferSingle`);
    /// `operator` is who moved them. From zero is a mint, to zero a burn.
    EditionTransfer {
        operator: Address,
        from: Address,
        to: Address,
        id: u64,
        amount: Amount,
    },
    /// Token or edition `id` has a new URI (ERC-1155 `URI`, EIP-4906).
    UriSet {
        id: u64,
    },

    // ── Any contract ───────────────────────────────────────────────────────
    /// A contract's own event, like Ethereum's logs: up to `MAX_TOPICS` 32-byte
    /// topics to search by (by convention the first names the event, for
    /// example the hash of `"Sold(address,uint128)"`), and up to
    /// `MAX_LOG_DATA` bytes of data. Which contract emitted it is recorded
    /// beside it, not in it.
    Log {
        topics: Vec<[u8; 32]>,
        data: Vec<u8>,
    },
}

impl Event {
    /// The event as bytes: one tag byte, then its fields in declaration order.
    pub fn encode(&self) -> Vec<u8> {
        if let Self::Log { topics, data } = self {
            let mut out = Writer::new().byte(LOG).byte(topics.len() as u8);
            for topic in topics {
                out = out.bytes(topic);
            }
            return out.bytes(data).finish();
        }
        let out = Writer::new();
        match *self {
            Self::OwnershipTransferred { previous, new } => out
                .byte(OWNERSHIP_TRANSFERRED)
                .address(previous)
                .address(new),
            Self::RoleGranted {
                role,
                account,
                sender,
            } => out
                .byte(ROLE_GRANTED)
                .role(role)
                .address(account)
                .address(sender),
            Self::RoleRevoked {
                role,
                account,
                sender,
            } => out
                .byte(ROLE_REVOKED)
                .role(role)
                .address(account)
                .address(sender),
            Self::Paused { account } => out.byte(PAUSED).address(account),
            Self::Unpaused { account } => out.byte(UNPAUSED).address(account),
            Self::Transfer { from, to, amount } => {
                out.byte(TRANSFER).address(from).address(to).amount(amount)
            }
            Self::Approval {
                owner,
                spender,
                amount,
            } => out
                .byte(APPROVAL)
                .address(owner)
                .address(spender)
                .amount(amount),
            Self::SpaceCreated { id, owner } => out.byte(SPACE_CREATED).number(id).address(owner),
            Self::NameClaimed { owner } => out.byte(NAME_CLAIMED).address(owner),
            Self::Posted {
                id,
                author,
                reply_to,
            } => out.byte(POSTED).number(id).address(author).number(reply_to),
            Self::MediaAdded { owner, size } => out.byte(MEDIA_ADDED).address(owner).number(size),
            Self::NftTransfer { from, to, id } => {
                out.byte(NFT_TRANSFER).address(from).address(to).number(id)
            }
            Self::NftApproval {
                owner,
                approved,
                id,
            } => out
                .byte(NFT_APPROVAL)
                .address(owner)
                .address(approved)
                .number(id),
            Self::ApprovalForAll {
                owner,
                operator,
                approved,
            } => out
                .byte(APPROVAL_FOR_ALL)
                .address(owner)
                .address(operator)
                .byte(u8::from(approved)),
            Self::EditionTransfer {
                operator,
                from,
                to,
                id,
                amount,
            } => out
                .byte(EDITION_TRANSFER)
                .address(operator)
                .address(from)
                .address(to)
                .number(id)
                .amount(amount),
            Self::UriSet { id } => out.byte(URI_SET).number(id),
            Self::Log { .. } => unreachable!("encoded above"),
        }
        .finish()
    }

    /// The inverse of `encode`. `BadInput` for unknown tags, short input or
    /// leftover bytes.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let mut input = Reader::new(bytes);
        let event = match input.byte()? {
            OWNERSHIP_TRANSFERRED => Self::OwnershipTransferred {
                previous: input.address()?,
                new: input.address()?,
            },
            ROLE_GRANTED => Self::RoleGranted {
                role: input.role()?,
                account: input.address()?,
                sender: input.address()?,
            },
            ROLE_REVOKED => Self::RoleRevoked {
                role: input.role()?,
                account: input.address()?,
                sender: input.address()?,
            },
            PAUSED => Self::Paused {
                account: input.address()?,
            },
            UNPAUSED => Self::Unpaused {
                account: input.address()?,
            },
            TRANSFER => Self::Transfer {
                from: input.address()?,
                to: input.address()?,
                amount: input.amount()?,
            },
            APPROVAL => Self::Approval {
                owner: input.address()?,
                spender: input.address()?,
                amount: input.amount()?,
            },
            SPACE_CREATED => Self::SpaceCreated {
                id: input.number()?,
                owner: input.address()?,
            },
            NAME_CLAIMED => Self::NameClaimed {
                owner: input.address()?,
            },
            POSTED => Self::Posted {
                id: input.number()?,
                author: input.address()?,
                reply_to: input.number()?,
            },
            MEDIA_ADDED => Self::MediaAdded {
                owner: input.address()?,
                size: input.number()?,
            },
            NFT_TRANSFER => Self::NftTransfer {
                from: input.address()?,
                to: input.address()?,
                id: input.number()?,
            },
            NFT_APPROVAL => Self::NftApproval {
                owner: input.address()?,
                approved: input.address()?,
                id: input.number()?,
            },
            APPROVAL_FOR_ALL => Self::ApprovalForAll {
                owner: input.address()?,
                operator: input.address()?,
                approved: match input.byte()? {
                    0 => false,
                    1 => true,
                    _ => return Err(Error::BadInput),
                },
            },
            EDITION_TRANSFER => Self::EditionTransfer {
                operator: input.address()?,
                from: input.address()?,
                to: input.address()?,
                id: input.number()?,
                amount: input.amount()?,
            },
            URI_SET => Self::UriSet {
                id: input.number()?,
            },
            LOG => {
                let count = usize::from(input.byte()?);
                if count > MAX_TOPICS {
                    return Err(Error::BadInput);
                }
                let mut topics = Vec::with_capacity(count);
                for _ in 0..count {
                    topics.push(input.bytes()?.try_into().map_err(|_| Error::BadInput)?);
                }
                let data = input.bytes()?.to_vec();
                if data.len() > MAX_LOG_DATA {
                    return Err(Error::BadInput);
                }
                Self::Log { topics, data }
            }
            _ => return Err(Error::BadInput),
        };
        input.end()?;
        Ok(event)
    }
}
