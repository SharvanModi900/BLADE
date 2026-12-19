//! An operating-system claim on a store directory, so that two processes cannot be inside one state.
//!
//! # Why this exists, and why it is not a lock file that people delete
//!
//! [`store`](crate::memory::store) documented the objection for years: *"a lock that survives a crashed owner
//! turns one bad call into a directory nobody can open until a person deletes a file."* That objection is
//! decisive against a **convention** — a file whose existence means *someone is here* — because a convention has
//! no owner, and a dead process cannot be asked whether it is still holding anything.
//!
//! An operating system's open file handle is not a convention. It has a kernel object behind it, and the kernel
//! closes it when the process ends for any reason at all: a normal return, a panic that unwinds, an aborted
//! assertion, or a termination that runs no code whatsoever. So this module claims a store by **holding a handle
//! open** rather than by writing down an intention, which is the difference between a promise and a fact. The file
//! it opens ([`LOCK_FILE`]) carries no claim in its bytes: they are empty, and the operating system is the only
//! thing that decides who is in. Requirement six of the design's locking section — *do not rely only on checking
//! whether a lock file exists* — is why nothing below treats existence as evidence about a live process. Existence
//! appears twice in this file, both times as the mechanism of an atomic claim (a `create_new` that two processes
//! cannot both win) and never as an answer to "is anybody home".
//!
//! # Sharing modes, which are the whole reader/writer rule
//!
//! Windows decides, per open, what later opens of the same file may ask for. Two combinations give the classic
//! reader/writer exclusion with no coordinator, no polling and no second process to arbitrate:
//!
//! | held | its share mode | a later reader | a later writer |
//! |---|---|---|---|
//! | [`Access::Exclusive`] | nothing (`0`) | refused | refused |
//! | [`Access::Shared`] | read only | **allowed** | refused |
//!
//! The asymmetry in the *requests* is what makes those rows work, and it is easy to get wrong: an exclusive claim
//! asks for write access even though it never writes a byte, because a reader shares only reading, and an
//! exclusive arrival has to be denied by something. A claim that asked merely to read would be admitted by the
//! very reader it exists to exclude. Neither handle ever writes, so a lock cannot be forged, renewed or hijacked
//! by tampering with its file, and an [`Access::Shared`] holder has no write access to the claim at all.
//!
//! Two further facts about the platform are baked into the private `take` below, and both were measured rather than
//! assumed, because each one fails *silently* if guessed at:
//!
//! * a read-only open may not also ask to create: the standard library refuses with "creating or truncating a
//!   file requires write or append access". So a reader that finds no claim file makes one in a separate step,
//!   and the handle it then holds is the read-only one whose share mode does the excluding;
//! * a file created *for read access* arrives with the read-only attribute, and a later request for write access
//!   on a read-only file is refused. Since a claim outlives the process that made it, that combination would
//!   turn the first `uar memory` of a store into a directory `uar run` can never enter. Every creation here
//!   therefore asks for write access, and the attributes come out ordinary.
//!
//! # One claim per process, which is what the registry is for
//!
//! A share mode binds *handles*, not processes, so a second handle from the same process is refused by the first
//! one exactly as a stranger's would be. That would be wrong here, because this build legitimately stands in its
//! own store twice: `uar memory` audits a directory while holding a read handle on it, and a [`Store`] is
//! [`Clone`] so that an activation can hand its store to the engine and get it back. Both would be refused by
//! this process's own claim.
//!
//! So the OS claim is held **once per directory per process**, in a registry, and further claims in the same
//! process are counted rather than repeated. The exclusion this module promises is across processes, which is the
//! accident a lock can prevent at all; inside one process the runtime is still the only thing that knows whether
//! two handles ought to agree, which is what the journal's version chain
//! ([`Frame::expects`](crate::memory::Frame::expects)) and the [`Transaction`](crate::transaction::Transaction)
//! probe have always been for. The one exception the registry does enforce in-process is a write arriving while
//! this same process is *reading*: that refusal is sound, and it is the reader's half of the same rule.
//!
//! # The writer slot, which is what makes one-writer-per-directory true *inside* one process
//!
//! A claim answers "may this process be here?". It cannot answer "may these two handles in this process append at
//! one moment?", and the difference is not academic: a [`Store`] is [`Clone`], and a second `Exclusive` claim on
//! the same directory is *counted* rather than refused by design. Two such handles each hold their own believed
//! version and their own [`Journal`](crate::memory::Journal), so both may ask to append. Whichever writes first
//! makes the other's expectation stale, and because an append is an ordinary `write_all`, both writes succeed:
//! the log ends up holding two frames claiming one version, and the store is only discovered to be broken at the
//! next open. That is the accident [`Frame::expects`](crate::memory::Frame::expects) was never built to prevent
//! — it detects, and detection after the bytes are written is the gap this section closes.
//!
//! So each directory's registry entry carries one **slot**, and a transaction holds it across its whole decision:
//! the probe, the verdict, the uniqueness scan over the working graph, and the append including its `sync_all`.
//! Holding it *across* the decision rather than around the write is the point. A slot taken only around the write
//! would still let two transactions both conclude they were next in line, which is the same race with better
//! manners rather than a race closed.
//!
//! Three rules keep the slot from becoming the thing that blocks a store:
//!
//! | rule | why it must hold |
//! |---|---|
//! | Readers never take one. | An audit, a journal replay and a verdict's witness read report bytes. Refusing them until a writer finished would make a store unreadable during its own commit, and they need no protection: a scan believes a frame only as far as it proves itself, so a tail caught mid-write is a *torn tail* and never a partial answer. |
//! | Nothing inside a slot takes a slot. | The critical section is a leaf — probe, decide, append, witness-read — and the witness read goes through a shared claim, which asks for no slot. A nested acquisition would deadlock on the first commit, so [`Store::commit_as`](crate::memory::Store::commit_as) takes the slot once and hands the held admission down. |
//! | One slot per directory, dying with this process's claim. | The slot lives on the registry entry, keyed by the canonical path and retired when this process's last guard goes. Two directories never queue behind each other, and a slot is never a global lock that outlives the work it guarded. |
//!
//! A held [`Admission`] cannot be detached from its directory's coordinator, and the reason is structural rather
//! than a rule somebody remembers: an `Admission` and the [`Slot`] it came from both keep the owning `Lock`
//! alive, and it is `Lock`'s release that decrements the counts and retires the entry. The entry therefore cannot
//! be replaced, and its slot cannot be swapped, while an append is in progress. [`Slot::is_same`] and
//! [`Admission::is_of`] turn that argument into a question a caller can ask.
//!
//! ## What a reader sees while that append is running
//!
//! Because a reader never queues, a read can land in the middle of a `write_all` plus `sync_all`. Four things
//! follow from how a journal is scanned, and they are the promise rather than an implementation detail:
//!
//! * **a frame is believed whole or not at all.** A length that the file does not hold, a body short of its
//!   length, or a checksum that does not match its bytes ends the replay at the last whole frame; the rest is a
//!   torn tail. A reader is never handed half a transaction, so it can never fold half a transaction into a
//!   state;
//! * **a reader writes nothing.** [`Journal::observe`](crate::memory::Journal::observe) reports the tail that
//!   [`Journal::attach`](crate::memory::Journal::attach) would truncate, and a handle opened to look cannot
//!   append past the tail it found — it refuses with [`Kind::Unwritable`] instead of burying bytes it had no
//!   right to settle. The truncating opening is the writing one, and it holds the slot across its repair, so a
//!   repair cannot overtake an in-flight append either;
//! * **damage that is not a tail refuses the open.** A frame with its length, body and checksum all present and a
//!   record set that contradicts its digest is a committed transaction gone bad; shortening history to keep
//!   reading is the guess this engine does not make;
//! * **a refusal in that window is transient and retrying is the remedy.** A read that arrived while the file was
//!   mid-append may be refused; asking again once nobody is appending answers normally, which is what a caller
//!   needs to know the difference between an accident being settled and a store being broken.
//!
//! `tests/memory.rs` exercises all four against a real concurrent writer:
//! `a_reader_beside_a_writing_thread_believes_whole_frames_and_changes_nothing` reads the directory repeatedly
//! while another transaction appends twenty-four frames, and `a_torn_tail_waits_for_the_slot_it_would_otherwise_trample`
//! shows the reading door answering beside a held slot while the repairing one waits.
//!
//! # Non-Windows: an honest weaker claim
//!
//! The standard library exposes a sharing mode on Windows only. Elsewhere this module falls back to the atomic
//! creation and says plainly what that buys and what it does not:
//!
//! * it keeps two cooperating processes out of one directory, which is the accident that matters in practice;
//! * it **cannot** detect a dead owner. A process killed between claiming and releasing leaves the file behind,
//!   so the refusal names the file and the remedy rather than stealing the claim — deleting another process's
//!   claim is exactly the guess this runtime refuses to make;
//! * a read-only open claims nothing there, because one file cannot express several simultaneous readers without
//!   a second protocol nobody has written.
//!
//! That asymmetry is why [`Access::Shared`] is a *request* rather than an assertion: on Windows it means the
//! operating system checked, and elsewhere it means this process is not the one standing in the way.
//!
//! # What the claim does not cover
//!
//! A person editing `state.uamj` in another program, a build that opens the journal without asking here, and a
//! network share whose server decides sharing rather than the local kernel. Sharing modes bind processes that
//! follow the protocol; that is what every advisory lock in the world means, and the journal's own version chain
//! is what catches the rest. The claim's job is to make the ordinary accident — a second window, a script, a
//! retry fired from a shell's history — impossible rather than merely detectable after the bytes are wrong.
//!
//! [`Store`]: crate::memory::Store

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use crate::diagnostic::Loc;
use crate::memory::error::{Error, Kind};

/// The file a store's claim lives under, beside its journal.
///
/// A separate file rather than a handle on `state.uamj` itself, for two reasons. The journal is opened and closed
/// repeatedly — an append, a probe, a replay, a header read — so a claim riding on that handle would either
/// block every probe or be released by the first commit. And a claim must not need the journal to be readable:
/// the whole point of refusing a second writer is to reach a directory *before* interpreting its bytes, which is
/// also what lets a claim be taken on a store whose log this build cannot parse.
pub const LOCK_FILE: &str = "state.uaml";

/// `FILE_SHARE_READ`, spelled here so the crate needs no Windows bindings. The value is fixed by the platform and
/// has been for decades; naming it is the whole of the knowledge this module requires of the API, which is why
/// requirement two (no new kernel dependencies) is satisfiable at all.
#[cfg(windows)]
const SHARE_READ: u32 = 0x0000_0001;

/// Why a process is entering a store directory.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Access {
    /// Reporting a state: a frame, an audit, an erase's proof. Several may hold this at once.
    Shared,
    /// Acting on a state: initializing, committing, checkpointing, pruning, destroying.
    Exclusive,
}

impl Access {
    /// The claim's own word for a report, so the reader of a refusal knows which of the two doors they were
    /// turned away from.
    pub fn label(self) -> &'static str {
        match self {
            Access::Shared => "read-only",
            Access::Exclusive => "exclusive",
        }
    }
}

/// The platform's claim on a directory, held by that directory's registry entry rather than by each guard.
///
/// On Windows this is the open handle whose lifetime the kernel governs, and closing it *is* the release.
/// Elsewhere it is the same handle kept open for the duration, with the file itself serving as the claim — so
/// `None` marks the read-only case that a single file cannot express.
#[cfg(windows)]
type Claim = File;

#[cfg(not(windows))]
type Claim = Option<File>;

/// What one process currently holds on one store directory.
struct Held {
    claim: Claim,
    /// Guards that may put bytes in the directory.
    writers: usize,
    /// Guards that only report what the directory holds.
    readers: usize,
    /// The directory's writer slot. Shared by every guard for this entry, so two handles counted onto one
    /// directory queue behind each other instead of both appending.
    gate: Arc<Mutex<()>>,
}

impl Held {
    fn entered(&mut self, access: Access) {
        match access {
            Access::Exclusive => self.writers += 1,
            Access::Shared => self.readers += 1,
        }
    }

    fn left(&mut self, access: Access) {
        match access {
            Access::Exclusive => self.writers = self.writers.saturating_sub(1),
            Access::Shared => self.readers = self.readers.saturating_sub(1),
        }
    }

    /// Whether this process has nobody left inside the directory, which is when the claim goes.
    fn idle(&self) -> bool {
        self.writers == 0 && self.readers == 0
    }

    /// Whether a write may be granted here, which needs a writer already present rather than a room full of
    /// readers.
    fn writing(&self) -> bool {
        self.writers > 0
    }
}

static CLAIMS: OnceLock<Mutex<BTreeMap<PathBuf, Held>>> = OnceLock::new();

fn claims() -> &'static Mutex<BTreeMap<PathBuf, Held>> {
    CLAIMS.get_or_init(|| Mutex::new(BTreeMap::new()))
}

/// Take the registry.
///
/// Recovering from a poison is deliberate. The counts decide only when this process's handle closes, and a panic
/// that skipped one leaves the claim held until the process exits — which is exactly what the kernel would have
/// done to the handle anyway. Refusing every later claim because a thread panicked while counting would turn a
/// harmless bookkeeping accident into a store nobody can open, the failure this module exists to prevent.
fn registry() -> MutexGuard<'static, BTreeMap<PathBuf, Held>> {
    claims()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The same argument applied to a writer slot, which is why a poison cannot strand a directory either.
///
/// A panic holding the slot leaves the *mutex* poisoned but the log whole: whatever the panicking thread had
/// written was already synced, and whatever it had not was never appended. Refusing every later commit because
/// one thread panicked would convert a single failed transaction into a store that cannot be written from this
/// process again, which is the failure mode the section above exists to prevent.
fn gate_of(gate: &Mutex<()>) -> MutexGuard<'_, ()> {
    gate.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A guard on one store directory's claim, released when this process's last guard for it goes.
///
/// Deliberately not `Clone`: a store that wants a second handle on the same claim takes an [`Arc`] of this one, so
/// that the release is the *last* handle's going rather than the first
/// guard's dropping. The handle itself is unreachable for the same reason: there is no way to ask a `Lock` for
/// its file, because the only interesting question about a claim is whether it is still held, and the only
/// honest answer to that is the operating system's.
#[derive(Debug)]
pub struct Lock {
    /// The registry's key: the claim file's path, under the directory's canonical name.
    claim: PathBuf,
    access: Access,
    /// The directory's writer slot, taken from this directory's registry entry rather than minted here.
    gate: Arc<Mutex<()>>,
}

/// A handle to one directory's writer slot.
///
/// Obtained from a [`Lock`] the caller already holds, and cheap to hand around: cloning one names the *same* slot
/// rather than opening a second queue. Two handles for one directory agree, because the slot belongs to the
/// registry entry and not to either guard — which is what makes an independently reopened store, a cloned store
/// and a carried handle all mean the same promise by the same name.
///
/// Deliberately useless on its own: there is no way to ask a `Slot` what it protects or to reach the directory
/// through it, because the only question worth asking is whether an append may start, and that is [`hold`]'s
/// answer.
///
/// [`hold`]: Slot::hold
#[derive(Clone, Debug)]
pub struct Slot {
    lock: Arc<Lock>,
}

/// One directory's writer slot, held for as long as this guard lives.
///
/// The guard is the whole of the promise: while it is alive, no other transaction in this process can be deciding
/// about the same directory, and the registry entry that carries the slot cannot be retired. Dropping it releases
/// the queue and hands the directory to whoever is next, or to nobody.
#[derive(Debug)]
pub struct Admission<'a> {
    lock: Arc<Lock>,
    /// Held for its `Drop` and read by nothing: the borrow it carries is what keeps the slot's directory alive
    /// for as long as this guard does, which is the whole of its use.
    _guard: MutexGuard<'a, ()>,
}

impl Lock {
    /// Where a directory's claim file lives.
    pub fn path(dir: &Path) -> PathBuf {
        dir.join(LOCK_FILE)
    }

    /// What this claim was asked for.
    pub fn access(&self) -> Access {
        self.access
    }

    /// Whether this handle may put bytes in the directory.
    ///
    /// A store asks rather than assumes, because the same `Store` type serves `uar memory` and `uar run`, and a
    /// read-only handle that could commit would make [`Access`] decorative.
    pub fn writes(&self) -> bool {
        self.access == Access::Exclusive
    }

    /// Claim `dir`, refusing a reportable [`Kind::InUse`] when another process is already inside it.
    ///
    /// Two guards for one directory in one process are counted, not refused twice: the operating system is asked
    /// only when this process is entering a directory it was not already in. See the module's statement of why a
    /// share mode binds handles rather than processes.
    pub fn acquire(dir: &Path, access: Access) -> Result<Lock, Error> {
        let key = Lock::path(&present(dir, access)?);
        let mut claims = registry();
        if let Some(held) = claims.get_mut(&key) {
            match access {
                // Reading is granted wherever this process is already in. A report taken while a store is open
                // for writing is the ordinary case: `uar memory` audits what it has just replayed.
                Access::Shared => held.entered(access),
                // Writing needs the process to be writing already. A second independent writer in one process is
                // not something a handle can arbitrate — the version chain catches that mistake — and a write
                // arriving behind this process's own readers is refused, because the state a reader is reporting
                // would move underneath it.
                Access::Exclusive if held.writing() => held.entered(access),
                Access::Exclusive => return Err(reading(&key)),
            }
            // The counted path hands back the slot the directory already has, which is the entire point: two
            // guards this process believes are independent are queued against one another from here on.
            let gate = held.gate.clone();
            return Ok(Lock {
                claim: key,
                access,
                gate,
            });
        }
        // Nobody in this process is here, so the operating system decides for the machine.
        let held = take(&key, access)?;
        let gate = Arc::new(Mutex::new(()));
        claims.insert(
            key.clone(),
            Held {
                claim: held,
                writers: usize::from(access == Access::Exclusive),
                readers: usize::from(access == Access::Shared),
                gate: gate.clone(),
            },
        );
        Ok(Lock {
            claim: key,
            access,
            gate,
        })
    }

    /// This directory's writer slot.
    ///
    /// Takes the guard by `Arc` rather than by reference because a held [`Admission`] must keep the claim alive:
    /// that is what makes an in-progress append impossible to detach from the directory it is writing into.
    /// Asking twice returns the same slot, so a caller may re-derive it whenever it suits rather than storing one.
    pub fn slot(self: &Arc<Self>) -> Slot {
        Slot { lock: self.clone() }
    }
}

impl Slot {
    /// Whether the slot the caller holds is this slot — the same directory's queue, not merely a compatible one.
    ///
    /// Compared on the shared allocation rather than on the claim's path, because two paths that spell one
    /// directory differently are one directory, and the pointer is the fact the registry already settled.
    pub fn is_same(&self, other: &Slot) -> bool {
        Arc::ptr_eq(&self.lock.gate, &other.lock.gate)
    }

    /// Wait for the directory, then hold its writer slot until the returned guard drops.
    ///
    /// Blocking rather than refusing is deliberate: a transaction that arrives second still gets to find out what
    /// happened by reading the log once it holds the slot, and it is the *log* that judges it — reporting
    /// [`UAR050`](crate::diagnostic::code::TX_VERSION_CONFLICT) for having believed a superseded version — rather
    /// than being obstructed by a concurrency detail it cannot see. Refusing here would turn an ordinary
    /// retryable conflict into a crash-shaped one.
    pub fn hold(&self) -> Admission<'_> {
        let _guard = gate_of(&self.lock.gate);
        Admission {
            lock: self.lock.clone(),
            _guard,
        }
    }

    /// Hold the writer slot if nobody else has it, and report that they do rather than waiting.
    ///
    /// Nothing in this build calls this yet, and it stays because a caller that must not block — a report that
    /// wants to say "a commit is in progress" instead of queueing behind it — has no other honest way to ask.
    pub fn try_hold(&self) -> Option<Admission<'_>> {
        let _guard = self.lock.gate.try_lock().ok()?;
        Some(Admission {
            lock: self.lock.clone(),
            _guard,
        })
    }
}

impl Admission<'_> {
    /// Whether this held slot still belongs to the directory `slot` names.
    ///
    /// True for every slot of the same directory, including one acquired after this admission began, and false for
    /// another directory's. A caller that carried an admission and a store separately asks this instead of hoping
    /// the two still refer to one place.
    pub fn is_of(&self, slot: &Slot) -> bool {
        Arc::ptr_eq(&self.lock.gate, &slot.lock.gate)
    }

    /// The claim this admission was taken under.
    pub fn access(&self) -> Access {
        self.lock.access
    }

    /// Whether the claim behind this admission may put bytes in the directory.
    pub fn writes(&self) -> bool {
        self.lock.writes()
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let mut claims = registry();
        // A missing entry means the registry was rebuilt after a panic, not that the claim was lost: the handle
        // lives as long as the process does, so nothing was left unlocked.
        let Some(held) = claims.get_mut(&self.claim) else {
            return;
        };
        held.left(self.access);
        if !held.idle() {
            return;
        }
        if let Some(held) = claims.remove(&self.claim) {
            // Where the file *is* the claim, it goes first, and a process that never reaches this line leaves it
            // behind — the documented hole, and the reason the fallback's refusal tells a person what to do
            // rather than guessing for them.
            #[cfg(not(windows))]
            if held.claim.is_some() {
                fs::remove_file(&self.claim).ok();
            }
            // Closing the handle is the release, and nothing else releases anything on Windows: the file stays
            // in the directory as a fixture, which the module's first section states and a test proves is
            // nobody's reason to refuse the next caller.
            drop(held.claim);
        }
    }
}

/// The directory a claim can live in, and the store's own answer when it cannot.
///
/// A claim is keyed on the *canonical* path, because `data\ledger`, `.\data\ledger` and `D:\UAR\data\ledger` are
/// one directory and refusing one for the others' sake would be a bug dressed as a safety measure.
fn present(dir: &Path, access: Access) -> Result<PathBuf, Error> {
    if !dir.is_dir() {
        match access {
            // A read of a directory that is not there is not a locking question. It is the store's own answer,
            // so it is reported under `Unreadable` and the claim makes nothing that a reader expected to find.
            Access::Shared => {
                return Err(Error::io(
                    Kind::Unreadable,
                    Loc::field(["store", "lock"]),
                    "store",
                    dir,
                    &io::Error::new(io::ErrorKind::NotFound, "no such directory"),
                ));
            }
            // Claiming a directory in order to build a store in it is the normal first act of
            // [`Store::create`](crate::memory::Store::create), so the parent chain is made rather than refused.
            Access::Exclusive => {
                fs::create_dir_all(dir).map_err(|error| io(Kind::Unwritable, dir, &error))?;
            }
        }
    }
    Ok(dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf()))
}

/// Take the platform's claim, keeping whatever handle makes it last.
///
/// Split out from [`Lock::acquire`] so that the matrix in the module's table can be tested handle by handle:
/// the registry above would otherwise answer a second claim from this process before the operating system ever
/// saw it, and the cross-process promise would be untested rather than merely unexercised.
#[cfg(windows)]
fn take(claim: &Path, access: Access) -> Result<Claim, Error> {
    use std::os::windows::fs::OpenOptionsExt;
    let mut open = OpenOptions::new();
    match access {
        // Read *and* write requested, nothing shared. The write request is what excludes a reader that shares
        // only reading; the handle never writes, and the first claim on a store also has to make the file —
        // `create_new` does both in one atomic step, so there is no window in which the creator is not the holder.
        Access::Exclusive => {
            let first = OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .share_mode(0)
                .open(claim);
            match first {
                Ok(held) => return Ok(held),
                // The file is a fixture of the directory now: claim it, and be refused if somebody else holds it.
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(in_use(access, claim, &error)),
            }
            open.read(true).write(true).share_mode(0);
        }
        // Read requested, read shared. A second reader arrives, is admitted, and shares read the same way, so
        // audits coexist; a writer's request for write access finds none shared and is refused.
        Access::Shared => {
            let again = OpenOptions::new()
                .read(true)
                .share_mode(SHARE_READ)
                .open(claim);
            match again {
                Ok(held) => return Ok(held),
                // No claim file yet. Make one — a read-only open cannot, and a file created for read access
                // would arrive read-only and block every later writer — then hold it the way a reader does.
                Err(error) if error.kind() == io::ErrorKind::NotFound => establish(claim, access)?,
                Err(error) => return Err(in_use(access, claim, &error)),
            }
            open.read(true).share_mode(SHARE_READ);
        }
    }
    open.open(claim)
        .map_err(|error| in_use(access, claim, &error))
}

/// Make the claim file, without holding a claim. Only a reader needs this, and only once per directory.
#[cfg(windows)]
fn establish(claim: &Path, access: Access) -> Result<(), Error> {
    match OpenOptions::new().write(true).create_new(true).open(claim) {
        Ok(_) => Ok(()),
        // Somebody else made it first, which is the normal outcome of two commands starting together.
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(in_use(access, claim, &error)),
    }
}

/// Take the platform's claim where no sharing mode exists: an atomic creation, and an admission about what that
/// cannot do.
#[cfg(not(windows))]
fn take(claim: &Path, access: Access) -> Result<Claim, Error> {
    match access {
        // One file cannot say how many readers it has, and a claim that refused readers would turn a harmless
        // audit into an error. So a read-only open asserts nothing here, and the module's comment above is what
        // tells a caller that this is weaker than Windows.
        Access::Shared => Ok(None),
        Access::Exclusive => {
            let mut held = match OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(claim)
            {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    // The claim exists. Whether its owner is alive is unanswerable without a process table this
                    // crate does not read, so the refusal states the fact and the remedy and leaves the file where
                    // the other process put it.
                    return Err(Error::new(
                        Kind::InUse,
                        Loc::field(["store", "lock"]),
                        "lock",
                        format!(
                            "a claim file is already there ({}): this platform cannot tell whether its owner is \
                             still running, so it is refused rather than taken. If no process has this store \
                             open, remove {}",
                            claim.display(),
                            LOCK_FILE
                        ),
                    ));
                }
                Err(error) => return Err(in_use(access, claim, &error)),
            };
            // The owner's process id, written for a person reading the directory and interpreted by nobody here: a
            // number cannot prove a process is alive, and nothing in this module decides that question.
            use std::io::Write as _;
            if let Err(error) = held
                .write_all(format!("{}\n", std::process::id()).as_bytes())
                .and_then(|()| held.flush())
            {
                drop(held);
                fs::remove_file(claim).ok();
                return Err(io(Kind::Unwritable, claim, &error));
            }
            Ok(Some(held))
        }
    }
}

/// Whether the platform refused because the file is *held*, which is the answer this module exists to give, as
/// opposed to a refusal that says something is wrong with the directory.
///
/// Matched on the platform's own number and not only on [`io::ErrorKind`], because the standard library reports
/// `ERROR_SHARING_VIOLATION` (32) as `Uncategorized` on a plain open — so an `ErrorKind` test alone would print
/// "the store could not be claimed" for the one event this whole file is about. The numbers are fixed by the
/// platform: 32 is a sharing violation, 33 a lock violation, and both mean that a live handle is in the way.
#[cfg(windows)]
fn held_elsewhere(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(32) | Some(33))
        || matches!(
            error.kind(),
            io::ErrorKind::WouldBlock | io::ErrorKind::PermissionDenied
        )
}

/// Elsewhere no open of a claim file can report a live holder, so nothing here claims to recognize one.
#[cfg(not(windows))]
fn held_elsewhere(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::WouldBlock
}

/// The refusal every path in this module shares, so that a denial says who is blocked, where, and what releases
/// them.
fn in_use(access: Access, claim: &Path, error: &io::Error) -> Error {
    Error::new(
        Kind::InUse,
        Loc::field(["store", "lock"]),
        "lock",
        format!(
            "a {} claim on {} was refused: {} [{}]",
            access.label(),
            claim.display(),
            if held_elsewhere(error) {
                "another process holds the store open"
            } else if error.kind() == io::ErrorKind::NotFound {
                "the store's directory disappeared while it was being claimed"
            } else {
                "the store could not be claimed"
            },
            error,
        ),
    )
}

/// The one refusal that is this process's own doing: a write arriving while a reader of the same process is
/// still reporting the state the write would move.
fn reading(claim: &Path) -> Error {
    Error::new(
        Kind::InUse,
        Loc::field(["store", "lock"]),
        "lock",
        format!(
            "this process is reading {} through a read-only claim, so a write here would move the state that \
             read is reporting; it waits for the reader to finish",
            claim.display()
        ),
    )
}

fn io(kind: Kind, path: &Path, error: &io::Error) -> Error {
    Error::io(kind, Loc::field(["store", "lock"]), "lock", path, error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn scratch(tag: &str) -> PathBuf {
        let nth = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("uar-lock-{}-{tag}-{nth}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    /// What this process holds on one directory: writers then readers. The registry is process-wide and tests
    /// run beside each other, so a count over the whole map would be somebody else's number.
    fn held(dir: &Path) -> (usize, usize) {
        let key = Lock::path(&dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf()));
        registry()
            .get(&key)
            .map(|held| (held.writers, held.readers))
            .unwrap_or((0, 0))
    }

    #[cfg(windows)]
    #[test]
    fn a_claim_file_that_nobody_holds_proves_nothing() {
        // The claim is the handle, never the file: a crashed owner's bytes must not block a live process
        // forever. This is requirement six, asserted the only way it can be — by leaving the file in place and
        // showing that the next claim is granted.
        let dir = scratch("fixture");
        let claim = Lock::path(&dir);
        fs::create_dir_all(&dir).expect("the directory is the store's");
        fs::write(&claim, b"").expect("an abandoned claim file");
        let lock = Lock::acquire(&dir, Access::Exclusive)
            .expect("an abandoned claim file is a fixture, not an occupant");
        assert!(lock.writes());
        assert!(
            claim.exists(),
            "the claim reopened the file, it did not replace it"
        );
        drop(lock);
        // Read only after the release. A held handle with an empty share mode shuts out even the process that
        // holds it, which is not a quirk to design around but the claim itself: wanting to look at one's own
        // lock file is the same mistake as wanting to write through another process's.
        assert_eq!(
            fs::read(&claim).expect("still there"),
            b"",
            "a claim writes no byte of its own on the way in"
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[cfg(not(windows))]
    #[test]
    fn a_claim_file_that_nobody_holds_proves_nothing() {
        // The honest half of the fallback: here the abandoned file *does* block, and the only promise this module
        // keeps is to say so plainly and name the file to remove rather than delete it on a guess.
        let dir = scratch("fixture");
        let claim = Lock::path(&dir);
        fs::create_dir_all(&dir).expect("the directory is the store's");
        fs::write(&claim, b"").expect("an abandoned claim file");
        let error =
            Lock::acquire(&dir, Access::Exclusive).expect_err("a leftover file is a claim here");
        assert_eq!(error.kind, Kind::InUse);
        assert!(error.detail.contains(LOCK_FILE), "{error}");
        assert!(error.detail.contains("remove"), "{error}");
        assert!(
            error.detail.contains("cannot tell whether its owner is"),
            "the refusal must not pretend to know: {error}"
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[cfg(windows)]
    #[test]
    fn the_claim_is_the_handle_and_closing_it_is_the_release() {
        // The row the registry would otherwise hide: a second handle, taken through the platform directly so
        // that this process's own bookkeeping is out of the way. This is what another *process* meets, because
        // a share mode binds handles and cannot tell which process a handle came from.
        let dir = scratch("raw");
        fs::create_dir_all(&dir).expect("the directory is the store's");
        let claim = Lock::path(&dir);
        let held = take(&claim, Access::Exclusive).expect("the first claim");
        let error = in_use_at_error(&claim, Access::Exclusive);
        assert_eq!(
            error.kind,
            Kind::InUse,
            "a writer refuses a writer: {error}"
        );
        drop(held);
        take(&claim, Access::Exclusive).expect("closing the handle is the release");
        fs::remove_dir_all(&dir).ok();
    }

    #[cfg(not(windows))]
    #[test]
    fn the_claim_is_the_handle_and_closing_it_is_the_release() {
        // The fallback's release is this process's own act rather than the kernel's: the guard closes the handle
        // *and* removes the file, and a process that dies before that line leaves the claim behind. That is the
        // documented hole, and the reason the refusal above names the file instead of stealing it.
        let dir = scratch("raw");
        fs::create_dir_all(&dir).expect("the directory is the store's");
        let claim = Lock::path(&dir);
        let held = take(&claim, Access::Exclusive).expect("the first claim");
        let error = in_use_at_error(&claim, Access::Exclusive);
        assert_eq!(
            error.kind,
            Kind::InUse,
            "a claim refuses a second writer: {error}"
        );
        drop(held);
        fs::remove_file(&claim).expect("the guard removes its own file");
        take(&claim, Access::Exclusive).expect("and only then is the directory free");
        fs::remove_dir_all(&dir).ok();
    }

    #[cfg(windows)]
    #[test]
    fn an_exclusive_claim_excludes_a_reader_as_well_as_a_writer() {
        // Why an exclusive claim requests write access it never uses: a reader asks only to read, so the only
        // thing that can turn it away is a held handle that shares nothing.
        let dir = scratch("excluded");
        fs::create_dir_all(&dir).expect("the directory is the store's");
        let claim = Lock::path(&dir);
        let held = take(&claim, Access::Exclusive).expect("the writer is in");
        in_use_at(
            &claim,
            Access::Shared,
            Kind::InUse,
            "a writer lets nobody else in, not even to look",
        );
        drop(held);
        take(&claim, Access::Shared).expect("the reader is admitted once the handle closes");
        fs::remove_dir_all(&dir).ok();
    }

    #[cfg(windows)]
    #[test]
    fn readers_coexist_and_a_writer_is_the_one_that_is_refused() {
        // The half of the table an exclusive-first ordering cannot show, and the half `uar memory` needs while a
        // frame is being painted by another process.
        let dir = scratch("readers");
        fs::create_dir_all(&dir).expect("the directory is the store's");
        let claim = Lock::path(&dir);
        let first =
            take(&claim, Access::Shared).expect("the first reader creates the file and holds it");
        drop(first);
        let first = take(&claim, Access::Shared).expect("and can hold it again");
        let second = take(&claim, Access::Shared).expect("a second reader is admitted");
        in_use_at(
            &claim,
            Access::Exclusive,
            Kind::InUse,
            "readers share, and neither lets a writer in",
        );
        drop(second);
        drop(first);
        take(&claim, Access::Exclusive).expect("both readers gone, the writer is in");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_claim_is_taken_from_a_directory_that_does_not_exist_yet() {
        // `Store::create` claims before it writes a journal, so the claim cannot require the directory it is
        // about to make.
        let dir = scratch("absent");
        let lock = Lock::acquire(&dir, Access::Exclusive).expect("an empty path is nobody else's");
        assert!(
            Lock::path(&dir).exists(),
            "the claim file is the handle's name"
        );
        drop(lock);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_read_only_claim_refuses_a_directory_that_is_not_there_without_making_one() {
        // Requirement five's other half: reporting a state must not be able to create the state it reports.
        let dir = scratch("quiet");
        let error = Lock::acquire(&dir, Access::Shared).expect_err("there is nothing to read");
        assert_eq!(error.kind, Kind::Unreadable, "{error}");
        assert!(!dir.exists(), "a refused read left no directory behind");
    }

    #[test]
    fn a_claim_taken_before_the_first_guard_goes_leaves_no_gap_for_a_stranger() {
        // The order a handover must use, and the reason it may: reopening while the first guard still stands is
        // counted against the same entry, so the operating-system handle never closes. Were the drop first and the
        // acquire second — as it was before this was fixed — the raw claim below would have been granted, and a
        // second process could have walked into a directory this one was still moving.
        let dir = scratch("handover");
        let migrating =
            Lock::acquire(&dir, Access::Exclusive).expect("the store is opened for writing");
        let reopened = Lock::acquire(&dir, Access::Exclusive).expect(
            "and the re-open is counted, not refused, because this process is already writing",
        );
        assert_eq!(held(&dir), (2, 0), "one directory, one entry, two guards");
        let claim = Lock::path(&dir);
        drop(migrating);
        assert_eq!(
            held(&dir),
            (1, 0),
            "the first guard's drop was a count and not a release"
        );
        in_use_at(
            &claim,
            Access::Exclusive,
            Kind::InUse,
            "a writer is still inside across the handover",
        );
        #[cfg(windows)]
        in_use_at(
            &claim,
            Access::Shared,
            Kind::InUse,
            "and so is every reader, because the handle that survives is the writer's",
        );
        drop(reopened);
        assert_eq!(held(&dir), (0, 0), "the last guard's drop is the release");
        take(&claim, Access::Exclusive).expect("and the directory is free again");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_mixed_entry_outlives_every_guard_but_its_last_writer_and_reader() {
        // The counts the registry keeps are one number per kind, and an entry that released on the first guard
        // of either kind would hand a stranger a store this process is still standing in — which is exactly what
        // `uar memory` does when it audits a directory it also has open.
        let dir = scratch("mixed");
        fs::create_dir_all(&dir).expect("a reader reports a directory that exists");
        let writing = Lock::acquire(&dir, Access::Exclusive).expect("the writer is in");
        let first =
            Lock::acquire(&dir, Access::Shared).expect("a report beside its own writer is counted");
        let second = Lock::acquire(&dir, Access::Shared).expect("and so is a second one");
        assert_eq!(held(&dir), (1, 2), "one entry, three guards");
        let claim = Lock::path(&dir);
        drop(first);
        assert_eq!(held(&dir), (1, 1), "a reader leaving is not the release");
        in_use_at(
            &claim,
            Access::Exclusive,
            Kind::InUse,
            "a stranger is still refused",
        );
        drop(second);
        assert_eq!(held(&dir), (1, 0), "and so is the next one");
        in_use_at(
            &claim,
            Access::Exclusive,
            Kind::InUse,
            "the writer is what remains",
        );
        drop(writing);
        assert_eq!(
            held(&dir),
            (0, 0),
            "the entry goes when its last writer and its last reader have both gone"
        );
        take(&claim, Access::Exclusive).expect("and the directory is free");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_writer_that_leaves_first_does_not_release_the_readers_still_inside() {
        // The other order, which a shutdown takes: the store's own guard goes while a report made from it is
        // still being printed. The entry keeps the handle the writer made, so a reader is not left holding an
        // unclaimed directory and the release is the last guard's whatever kind it was.
        let dir = scratch("writer-first");
        fs::create_dir_all(&dir).expect("a reader reports a directory that exists");
        let writing = Lock::acquire(&dir, Access::Exclusive).expect("claimed");
        let reading = Lock::acquire(&dir, Access::Shared).expect("a report counted beside it");
        drop(writing);
        assert_eq!(held(&dir), (0, 1), "the writer's going was a count");
        let also = Lock::acquire(&dir, Access::Shared).expect("a second reader joins the first");
        assert_eq!(held(&dir), (0, 2));
        // A write arriving behind this process's readers is refused rather than counted: the state being
        // reported would move under the report. That is the registry's own rule, not the platform's.
        let error = Lock::acquire(&dir, Access::Exclusive)
            .expect_err("no writer walks in behind a reader of the same store");
        assert_eq!(error.kind, Kind::InUse);
        #[cfg(windows)]
        in_use_at(
            &Lock::path(&dir),
            Access::Exclusive,
            Kind::InUse,
            "and the handle the writer made is still what holds the directory",
        );
        drop(also);
        drop(reading);
        assert_eq!(held(&dir), (0, 0), "both readers gone, and only then");
        take(&Lock::path(&dir), Access::Exclusive).expect("the store is free again");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn two_guards_for_one_directory_are_one_entry_counted_twice() {
        // `Store` is `Clone`, and a claim that ended with the first guard would hand a stranger the directory
        // while the clone is still committing into it. The release is the *last* guard's, not the first's.
        let dir = scratch("counted");
        let first = Arc::new(Lock::acquire(&dir, Access::Exclusive).expect("claimed"));
        let also = first.clone();
        assert_eq!(held(&dir), (1, 0), "one directory, one entry");
        drop(first);
        let claim = Lock::path(&dir);
        in_use_at(
            &claim,
            Access::Exclusive,
            Kind::InUse,
            "the clone still holds it",
        );
        assert_eq!(
            held(&dir),
            (1, 0),
            "the first guard's drop was not the release"
        );
        drop(also);
        assert_eq!(held(&dir), (0, 0), "and the last guard's drop is");
        take(&claim, Access::Exclusive).expect("the store is free again once its owner is gone");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_write_arriving_behind_this_processs_own_readers_is_refused() {
        // The one in-process refusal, and the one that is sound without a coordinator: the reader is reporting a
        // state, and the writer would move it mid-report.
        let dir = scratch("reader-first");
        fs::create_dir_all(&dir).expect("a reader reports a directory that exists");
        let reader = Lock::acquire(&dir, Access::Shared).expect("a read-only claim");
        let error = Lock::acquire(&dir, Access::Exclusive)
            .expect_err("a write does not walk in behind a reader of the same store");
        assert_eq!(error.kind, Kind::InUse);
        assert!(error.detail.contains("is reading"), "{error}");
        drop(reader);
        Lock::acquire(&dir, Access::Exclusive).expect("once the reader is done, the writer is in");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn two_spellings_of_one_directory_are_one_claim() {
        // A claim keyed on a string would let `data\ledger` and `.\data\ledger` each hold the directory, and the
        // second would then be refused by the first — a refusal no other process caused.
        let dir = scratch("spelling");
        fs::create_dir_all(&dir).expect("a reader reports a directory that exists");
        let lock = Lock::acquire(&dir, Access::Shared).expect("claimed");
        let spelled = dir.join(".");
        let also = Lock::acquire(&spelled, Access::Shared)
            .expect("the second spelling is counted, not claimed twice");
        assert_eq!(held(&dir), (0, 2), "{:?} vs {:?}", dir, spelled);
        drop(also);
        drop(lock);
        assert_eq!(held(&dir), (0, 0), "both guards belonged to one entry");
        fs::remove_dir_all(&dir).ok();
    }

    #[cfg(windows)]
    #[test]
    fn the_refusal_names_the_file_a_caller_can_act_on() {
        let dir = scratch("message");
        let held = Lock::acquire(&dir, Access::Exclusive).expect("claimed");
        let claim = Lock::path(&dir);
        let text = in_use_at_error(&claim, Access::Exclusive)
            .diagnostic()
            .message;
        assert!(text.contains(LOCK_FILE), "{text}");
        assert!(
            text.contains("another process holds the store open"),
            "the OS sentence has to survive into the report: {text}"
        );
        assert!(text.contains("exclusive"), "{text}");
        drop(held);
        fs::remove_dir_all(&dir).ok();
    }

    fn in_use_at_error(claim: &Path, access: Access) -> Error {
        take(claim, access).expect_err("the claim should not be given twice")
    }

    fn in_use_at(claim: &Path, access: Access, wanted: Kind, because: &str) {
        let error = in_use_at_error(claim, access);
        assert_eq!(error.kind, wanted, "{because}: {error}");
        assert_eq!(error.kind.code(), crate::diagnostic::code::MEM_STORE_LOCKED);
    }
}
