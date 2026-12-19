//! What a directory reported when it was read rather than opened.
//!
//! [`Audit`] is the value [`Store::audit`](super::Store::audit) produces for `uar memory`: every number re-derived
//! from the checkpoint and the log, so a store whose memory disagreed with its own file is caught here rather than
//! trusted. It is data, and deliberately not a live handle — the claim on the directory is released before this is
//! returned.

use crate::identity::AppVersion;
use crate::memory::error::Error;
use crate::memory::graph::Graph;
use crate::memory::journal::{Frame, Replay};
use crate::memory::record::Record;
use crate::memory::schema::Schema;
use crate::memory::store::{Recovery, StoreHeader};

/// What a directory reported when it was read rather than opened.
#[derive(Clone, Debug)]
pub struct Audit {
    /// What the file's own header frame claims, which is where the store was created.
    pub header: StoreHeader,
    /// Which version the store is at: the header's, or the last step its log records.
    pub reached: AppVersion,
    /// The schema steps the log records, oldest first. Empty for a store that has never been migrated, which is
    /// what makes an unmigrated directory distinguishable from a migrated one on a report instead of by guesswork.
    pub migrations: Vec<(AppVersion, AppVersion)>,
    /// The last version the log proved.
    pub version: u64,
    pub commits: usize,
    /// Every record the log holds, including those a checkpoint already covered.
    pub records: usize,
    pub journal_bytes: u64,
    /// The state the checkpoint and the log together produce.
    pub state: Graph,
    pub recovery: Recovery,
    /// Every transaction the log proved, oldest first. The counts above are a summary of this, and a report
    /// that only said "6 records" could not answer the question a person recovering a store actually asks,
    /// which is *which* six.
    pub log: Replay,
}

impl Audit {
    pub fn digest(&self) -> Result<u64, Error> {
        self.state.digest()
    }

    /// How many transactions carried a schema step.
    ///
    /// Counted from the frames and not read off [`migrations`](Audit::migrations), because the two differ in the
    /// case a report has to state honestly: one transaction may record two steps, and a store migrated twice is
    /// then one transaction rather than the two a list of steps implies. A reader deciding whether to trust a
    /// directory wants the number of commits that moved it, which is what this counts.
    pub fn carried_by(&self) -> usize {
        self.log
            .frames
            .iter()
            .filter(|frame| {
                frame
                    .records
                    .iter()
                    .any(|record| matches!(record, Record::Upgraded { .. }))
            })
            .count()
    }

    /// Whether the recovered state is one this definition would authorise. One of the checks `uar memory`
    /// reports, and the only one that needs the definition as well as the directory.
    pub fn check_against(&self, schema: &Schema) -> Result<(), Error> {
        schema.check(&self.state)
    }

    /// The commits a report should show: the most recent `count`, oldest first, or every transaction when the
    /// log is shorter than that. A store with four thousand commits is not served by printing four thousand
    /// lines, and a store with three is not served by a window that silently drops two.
    pub fn recent(&self, count: usize) -> &[Frame] {
        let skip = self.log.frames.len().saturating_sub(count);
        &self.log.frames[skip..]
    }

    /// The counts a report prints beside the digest.
    pub fn counts(&self) -> (usize, usize, usize, usize) {
        (
            self.state.objects(),
            self.state.links(),
            self.state.cells(),
            self.state.edge_cells(),
        )
    }
}
