//! The receive loop shared by servers.

use crate::{CapId, MessageBuffer, Received, Rights, SysError, cap_delete};

/// What a server does about one message.
pub enum Answer {
    /// Reply now. The capability, if any, goes to the caller with send and
    /// grant rights and is then deleted here; `length` bytes of the message
    /// buffer go along as data.
    Reply {
        words: [u64; 4],
        cap: Option<CapId>,
        length: usize,
    },
    /// No reply now: the call was saved for later, or the message was a
    /// notice that needs none.
    Later,
    /// Like `Reply`, passing the capability with exactly `rights`.
    ReplyWith {
        words: [u64; 4],
        cap: CapId,
        rights: Rights,
    },
}

impl Answer {
    /// A reply with status words and no data.
    pub fn words(words: [u64; 4]) -> Self {
        Self::Reply {
            words,
            cap: None,
            length: 0,
        }
    }

    /// A reply with a status word only.
    pub fn status(status: u64) -> Self {
        Self::words([status, 0, 0, 0])
    }
}

/// Receives on `endpoint` forever, answering each message as `handle`
/// says. Message data arrives in, and replies are sent from, `buffer`.
pub fn serve(
    endpoint: CapId,
    buffer: &mut MessageBuffer,
    mut handle: impl FnMut(&mut MessageBuffer, Received) -> Answer,
) -> ! {
    let mut next: Result<Received, SysError> = buffer.recv(endpoint);
    loop {
        let request = match next {
            Ok(request) => request,
            Err(_) => {
                // The caller is gone or the call failed; wait for the next.
                next = buffer.recv(endpoint);
                continue;
            }
        };
        next = match handle(buffer, request) {
            Answer::Reply { words, cap, length } => {
                let pass = cap.map(|cap| (cap, Rights::SEND | Rights::GRANT));
                let next = buffer.reply_recv(endpoint, words, pass, length);
                // The copy sent with the reply belongs to the caller now.
                if let Some(cap) = cap {
                    let _ = cap_delete(cap);
                }
                next
            }
            Answer::ReplyWith { words, cap, rights } => {
                let next = buffer.reply_recv(endpoint, words, Some((cap, rights)), 0);
                let _ = cap_delete(cap);
                next
            }
            Answer::Later => buffer.recv(endpoint),
        };
    }
}
