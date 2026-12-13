//! One 3D context per open file description: the row, and the two ways it
//! enters and leaves the card's table.
//!
//! The card's table lives in `drivers/drm/`, which is machine-only, so the
//! decision that matters here - a context belongs to a *description*, and the
//! description's close takes it away - cannot be checked from there. It is
//! pure, so it sits here and a host test drives it with its own rows.
//!
//! # Why the close is not optional
//!
//! A context is the widest-lived thing a 3D client makes: `CONTEXT_INIT`,
//! `EXECBUFFER`, `TRANSFER3D` and `RESOURCE_CREATE` on a virgl card all create
//! one, implicitly or explicitly, and the card keeps it by the description's
//! address (`crate::vfs::File::ofd`). Without a close hook, a program that
//! opens `/dev/dri/card0`, makes a resource and closes the descriptor leaves
//! the row in a global `Vec` for the rest of the boot; the table is kernel
//! heap, so a loop of those is a machine that ends in the allocator's failure
//! handler (`docs/notes/` §8.0).
//!
//! The same address is also **reusable**. An `ofd` is the `Arc<File>`'s
//! address, so the next description the allocator hands that block inherits
//! the old row: its id (a context the device made for a file that is gone),
//! its `created` flag (so the new file's explicit `CONTEXT_INIT` answers
//! `EEXIST` for a context it never made) and its attached-resource list (so a
//! submission may name a resource this file never imported). Removing the row
//! is what makes a reused address start clean.

use alloc::vec::Vec;

/// One open file description's 3D context.
///
/// Per *description* rather than per process, for the reason the DRM master is
/// (`MASTER_OFD`): the identity that survives a seat manager handing a card
/// over `SCM_RIGHTS` is the description, and Linux's context hangs off
/// `drm_file->driver_priv`, which is the same thing.
pub struct Context {
    /// The file description that made it - `crate::vfs::File::ofd`.
    pub ofd: u64,
    /// The id the device knows the context by. The card chooses it, from 1: 0
    /// is the protocol's "no context", which is what every 2D header carries.
    pub id: u32,
    /// Whether the *device* has been told to make it.
    ///
    /// Linux's `context_created`, and the whole reason `CONTEXT_INIT` can
    /// answer `EEXIST`: the first 3D command a file makes creates the context
    /// implicitly, so an explicit request arrives second. Only the card sets
    /// it, after the device accepted the create.
    pub created: bool,
    /// The next fence id to hand out for this context.
    ///
    /// Per context because a fence id names a command within *that* context's
    /// rings, which is why Linux allocates a `dma_fence_context` per file
    /// rather than numbering globally. It starts at 1 so 0 keeps meaning "no
    /// fence".
    pub next_fence: u64,
    /// The device resource ids this context has been told about, in the order
    /// they were attached.
    ///
    /// Kept so that a stream or a transfer names each of its resources to the
    /// device once rather than on every request. Its lifetime is the
    /// context's, and a context's lifetime is its file description's - so a
    /// second file that names the same resource is told about it from scratch,
    /// which is the guarantee vrend's per-context resource table asks for.
    pub attached: Vec<u32>,
}

impl Context {
    /// A context the device has not been told about yet.
    pub fn new(ofd: u64, id: u32) -> Context {
        Context {
            ofd,
            id,
            created: false,
            next_fence: 1,
            attached: Vec::new(),
        }
    }
}

/// This description's context, opening one with `fresh_id()` if it has none.
///
/// Allocating an id is bookkeeping and sends nothing - the command that *uses*
/// a context is what has to be told, and the card does that once the device
/// has accepted the create.
pub fn open<F: FnOnce() -> u32>(
    contexts: &mut Vec<Context>,
    ofd: u64,
    fresh_id: F,
) -> &mut Context {
    if let Some(at) = contexts.iter().position(|context| context.ofd == ofd) {
        return &mut contexts[at];
    }
    let id = fresh_id();
    contexts.push(Context::new(ofd, id));
    let at = contexts.len() - 1;
    &mut contexts[at]
}

/// The one mutable row `ofd` names, if it is still there.
pub fn find_mut(contexts: &mut [Context], ofd: u64) -> Option<&mut Context> {
    contexts.iter_mut().find(|context| context.ofd == ofd)
}

/// Take `ofd`'s context out of the table, answering the id the device must be
/// told to destroy - `Some` only when the device was actually told to make it.
///
/// A row the device never made is dropped without a command: `CONTEXT_INIT`
/// opens one to answer its `EEXIST` check, so a server that refuses the
/// parameters still leaves a row, and that row owes the device nothing.
pub fn close(contexts: &mut Vec<Context>, ofd: u64) -> Option<u32> {
    let at = contexts.iter().position(|context| context.ofd == ofd)?;
    let context = contexts.remove(at);
    context.created.then_some(context.id)
}

#[cfg(test)]
mod tests {
    use super::{Context, close, find_mut, open};
    use alloc::vec::Vec;

    #[test]
    fn a_closed_description_takes_its_context_with_it() {
        let mut contexts = Vec::new();
        let mut next = 1u32;
        {
            let context = open(&mut contexts, 0x1000, || {
                let id = next;
                next += 1;
                id
            });
            assert_eq!((context.id, context.created), (1, false));
            context.created = true;
        }
        assert_eq!(
            open(&mut contexts, 0x1000, || 99).id,
            1,
            "a second request answers the context this description already has"
        );

        assert_eq!(
            close(&mut contexts, 0x1000),
            Some(1),
            "the device made it, so the close has an id to destroy"
        );
        assert!(
            contexts.is_empty(),
            "the row is gone, so a reused address starts clean"
        );

        // The same address is a new file: a new id and a context the device has
        // not made. A row left behind would answer the old id and `EEXIST`.
        let reused = open(&mut contexts, 0x1000, || 2);
        assert_eq!((reused.id, reused.created), (2, false));
        assert_eq!(
            close(&mut contexts, 0x9999),
            None,
            "an address with no row owes nothing"
        );
        assert_eq!(contexts.len(), 1, "and takes nothing else with it");
    }

    #[test]
    fn a_create_close_loop_keeps_no_context_rows() {
        let mut contexts = Vec::new();
        let mut next = 1u32;
        for round in 0..10_000u64 {
            let ofd = 0x2000 + round % 3;
            open(&mut contexts, ofd, || {
                let id = next;
                next += 1;
                id
            });
            let _ = close(&mut contexts, ofd);
        }
        assert!(
            contexts.is_empty(),
            "a create/close loop must not grow the machine's context table"
        );
    }

    #[test]
    fn find_mut_answers_only_the_row_it_names() {
        let mut contexts = Vec::new();
        open(&mut contexts, 7, || 1);
        open(&mut contexts, 8, || 2);
        assert_eq!(find_mut(&mut contexts, 8).map(|c| c.id), Some(2));
        assert_eq!(find_mut(&mut contexts, 9).map(|c| c.id), None);
        let context: &mut Context = find_mut(&mut contexts, 7).unwrap();
        context.next_fence = 41;
        assert_eq!(contexts[0].next_fence, 41);
    }
}
