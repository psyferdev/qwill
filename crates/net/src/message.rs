//! What nodes say to each other, inside encrypted frames.
//!
//! | tag | message | meaning |
//! |---|---|---|
//! | 0 | `Status` | where my chain is (sent first, and now and then) |
//! | 1 | `Tx` | a transaction for the pool |
//! | 2 | `Proposal` | the leader's block for a slot |
//! | 3 | `Vote` | a validator's vote for a block |
//! | 4 | `GetBlocks` | send me final blocks from this slot on |
//! | 5 | `Blocks` | final blocks, each with the votes that made it final |
//! | 6 | `GetPeers` | who else do you know? |
//! | 7 | `Peers` | node ids and addresses |
//! | 8 | `Ping` / 9 `Pong` | still there? |
//!
//! Dev notes:
//! - Every message checks its own sizes as it reads: a peer cannot make a node
//!   allocate more than a frame holds.
//! - Nothing here is trusted. Transactions, blocks and votes are checked by
//!   the chain like any others; a block from `Blocks` is final only once its
//!   votes make a quorum (`Chain::finalize`).

use crate::identity::NodeId;
use crate::{Error, Result};
use qwill_chain::{Block, Hash, Tx, Vote};

/// Most blocks one `Blocks` answer carries.
pub const MAX_BLOCKS_PER_ANSWER: u32 = 64;
/// Most peers one `Peers` answer carries.
pub const MAX_PEERS_PER_ANSWER: usize = 32;

/// A final block and the votes that made it final.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Certified {
    pub block: Block,
    pub votes: Vec<Vote>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    Status {
        /// The slot my next block fills.
        next_slot: u64,
        /// My head block's id.
        head: Hash,
        /// Where I take connections (`host:port`), or empty.
        listen: String,
    },
    Tx(Tx),
    Proposal(Block),
    Vote(Vote),
    GetBlocks {
        from: u64,
        max: u32,
    },
    Blocks(Vec<Certified>),
    GetPeers,
    /// `(node id, "host:port")` pairs.
    Peers(Vec<(NodeId, String)>),
    Ping(u64),
    Pong(u64),
}

impl Message {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        match self {
            Self::Status {
                next_slot,
                head,
                listen,
            } => {
                out.push(0);
                out.extend_from_slice(&next_slot.to_be_bytes());
                out.extend_from_slice(head);
                put_bytes(&mut out, listen.as_bytes());
            }
            Self::Tx(tx) => {
                out.push(1);
                out.extend_from_slice(&tx.encode());
            }
            Self::Proposal(block) => {
                out.push(2);
                out.extend_from_slice(&block.encode());
            }
            Self::Vote(vote) => {
                out.push(3);
                out.extend_from_slice(&vote.encode());
            }
            Self::GetBlocks { from, max } => {
                out.push(4);
                out.extend_from_slice(&from.to_be_bytes());
                out.extend_from_slice(&max.to_be_bytes());
            }
            Self::Blocks(list) => {
                out.push(5);
                put_len(&mut out, list.len());
                for c in list {
                    put_bytes(&mut out, &c.block.encode());
                    put_len(&mut out, c.votes.len());
                    for v in &c.votes {
                        put_bytes(&mut out, &v.encode());
                    }
                }
            }
            Self::GetPeers => out.push(6),
            Self::Peers(list) => {
                out.push(7);
                put_len(&mut out, list.len());
                for (id, addr) in list {
                    out.extend_from_slice(&id.0);
                    put_bytes(&mut out, addr.as_bytes());
                }
            }
            Self::Ping(n) => {
                out.push(8);
                out.extend_from_slice(&n.to_be_bytes());
            }
            Self::Pong(n) => {
                out.push(9);
                out.extend_from_slice(&n.to_be_bytes());
            }
        }
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let (&tag, rest) = bytes.split_first().ok_or(Error::BadMessage("empty"))?;
        let mut r = Cursor(rest);
        let message = match tag {
            0 => Self::Status {
                next_slot: r.u64()?,
                head: r.array()?,
                listen: r.address()?,
            },
            1 => return Ok(Self::Tx(Tx::decode(rest).map_err(|_| bad("transaction"))?)),
            2 => {
                return Ok(Self::Proposal(
                    Block::decode(rest).map_err(|_| bad("block"))?,
                ))
            }
            3 => return Ok(Self::Vote(Vote::decode(rest).map_err(|_| bad("vote"))?)),
            4 => Self::GetBlocks {
                from: r.u64()?,
                max: r.u32()?,
            },
            5 => {
                let n = r.len(MAX_BLOCKS_PER_ANSWER as usize)?;
                let mut list = Vec::with_capacity(n);
                for _ in 0..n {
                    let block = Block::decode(r.bytes()?).map_err(|_| bad("block"))?;
                    let votes = r.len(qwill_chain::MAX_SEATS)?;
                    let mut list_votes = Vec::with_capacity(votes);
                    for _ in 0..votes {
                        list_votes.push(Vote::decode(r.bytes()?).map_err(|_| bad("vote"))?);
                    }
                    list.push(Certified {
                        block,
                        votes: list_votes,
                    });
                }
                Self::Blocks(list)
            }
            6 => Self::GetPeers,
            7 => {
                let n = r.len(MAX_PEERS_PER_ANSWER)?;
                let mut list = Vec::with_capacity(n);
                for _ in 0..n {
                    let id = NodeId(r.array()?);
                    list.push((id, r.address()?));
                }
                Self::Peers(list)
            }
            8 => Self::Ping(r.u64()?),
            9 => Self::Pong(r.u64()?),
            _ => return Err(bad("unknown message")),
        };
        if !r.0.is_empty() {
            return Err(bad("extra bytes"));
        }
        Ok(message)
    }
}

fn bad(what: &'static str) -> Error {
    Error::BadMessage(what)
}

fn put_len(out: &mut Vec<u8>, n: usize) {
    out.extend_from_slice(&(n as u32).to_be_bytes());
}

fn put_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    put_len(out, bytes.len());
    out.extend_from_slice(bytes);
}

struct Cursor<'a>(&'a [u8]);

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let (head, tail) = self.0.split_at_checked(n).ok_or(bad("cut short"))?;
        self.0 = tail;
        Ok(head)
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into().expect("4")))
    }
    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_be_bytes(self.take(8)?.try_into().expect("8")))
    }
    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        Ok(self.take(N)?.try_into().expect("N"))
    }
    fn len(&mut self, max: usize) -> Result<usize> {
        let n = self.u32()? as usize;
        if n > max {
            return Err(bad("too many items"));
        }
        Ok(n)
    }
    /// A `host:port` (or empty), at most 255 bytes.
    fn address(&mut self) -> Result<String> {
        let bytes = self.bytes()?;
        if bytes.len() > 255 {
            return Err(bad("address"));
        }
        String::from_utf8(bytes.to_vec()).map_err(|_| bad("address"))
    }

    fn bytes(&mut self) -> Result<&'a [u8]> {
        let n = self.u32()? as usize;
        self.take(n)
    }
}
