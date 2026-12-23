// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Store a small independent high-water mark on a separate trusted volume.
//! Prevents rollback of the node data directory alone. This does not protect
//! against rollback of both volumes, arbitrary edits or cloned keys.
use super::*;
use aptos_infallible::Mutex;

const POSITION: u8 = 10;
const HEAD: Key = Key(POSITION, 0);

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct Position {
    epoch: u64,
    sequence: u64,
    digest: HashValue,
}

#[derive(Deserialize, Serialize)]
struct Update {
    previous: Position,
    next: Position,
}

pub(crate) struct Witness {
    db: DB,
    serial: Mutex<()>,
}

impl Witness {
    pub(crate) fn open(root: &Path, data: &Path, author: Author) -> Result<Arc<Self>> {
        let safety = root.join("safety").canonicalize()?;
        ensure!(
            !safety.starts_with(data.canonicalize()?),
            "witness must be outside validator data"
        );
        let db = Journal::open_db(
            &safety,
            "simple-it-fence",
            &bcs::to_bytes(&(1u32, author))?,
            true,
        )?;
        Ok(Arc::new(Self {
            db,
            serial: Mutex::new(()),
        }))
    }

    fn head(&self) -> Result<Option<Position>> {
        self.db
            .get::<Records>(&HEAD)?
            .map(|v| Ok(bcs::from_bytes(&v)?))
            .transpose()
    }

    fn store(&self, position: Position) -> Result<()> {
        self.db.put::<Records>(&HEAD, &bcs::to_bytes(&position)?)?;
        Ok(())
    }

    pub(super) fn bind(
        self: &Arc<Self>,
        db: &DB,
        epoch: u64,
        header: &[u8],
        fresh: bool,
    ) -> Result<Fence> {
        let _lock = self.serial.lock();
        let start = Position {
            epoch,
            sequence: 0,
            digest: HashValue::sha3_256_of(header),
        };
        let current = self.head()?;
        let local = Fence::read(db)?;
        let external = match current {
            Some(p) if p.epoch == epoch => p,
            prior => {
                ensure!(
                    fresh
                        && local.is_none()
                        && prior.is_none_or(|p| p.epoch.checked_add(1) == Some(epoch)),
                    "stale or discontinuous witness epoch"
                );
                self.store(start)?;
                start
            },
        };
        let position = local.as_ref().map_or(start, |u| u.next);
        if position != external {
            // A crash after the local batch and before the independent
            // write leaves exactly one unannounced successor. Adopt only
            // that direct descendant. Never move the witness backwards.
            let update = local.context("missing local vote history")?;
            ensure!(
                update.previous == external
                    && position.epoch == epoch
                    && external.sequence.checked_add(1) == Some(position.sequence),
                "journal rollback or fork"
            );
            self.store(position)?;
        }
        Ok(Fence {
            witness: self.clone(),
            start,
        })
    }
}

pub(super) struct Fence {
    witness: Arc<Witness>,
    start: Position,
}

impl Fence {
    fn read(db: &DB) -> Result<Option<Update>> {
        db.get::<Records>(&HEAD)?
            .map(|v| Ok(bcs::from_bytes(&v)?))
            .transpose()
    }

    // A local outbox row becomes signable only once its witness is durable.
    // A worker draining the previous epoch must not start another job.
    pub(super) fn published<T>(
        &self,
        db: &DB,
        read: impl FnOnce() -> Result<T>,
    ) -> Result<Option<T>> {
        let _lock = self.witness.serial.lock();
        let head = self.witness.head()?.context("missing witness head")?;
        if head.epoch > self.start.epoch {
            return Ok(None);
        }
        ensure!(
            head == Self::read(db)?.map_or(self.start, |u| u.next),
            "unpublished Simple-IT outbox"
        );
        read().map(Some)
    }

    pub(super) fn write<T: Serialize>(
        &self,
        db: &DB,
        mut batch: SchemaBatch,
        statement: &T,
    ) -> Result<()> {
        let _lock = self.witness.serial.lock();
        let previous = Self::read(db)?.map_or(self.start, |u| u.next);
        ensure!(
            self.witness.head()? == Some(previous),
            "stale Simple-IT writer"
        );
        let next = Position {
            epoch: previous.epoch,
            sequence: previous
                .sequence
                .checked_add(1)
                .context("witness overflow")?,
            digest: HashValue::sha3_256_of(&bcs::to_bytes(&(previous, statement))?),
        };
        batch.put::<Records>(&HEAD, &bcs::to_bytes(&Update { previous, next })?)?;
        db.write_schemas(batch)?;
        self.witness.store(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn witness_recovers_only_one_unpublished_step_and_rejects_rollback() {
        let data = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("safety")).unwrap();
        let author = Author::ONE;
        let open = || Witness::open(root.path(), data.path(), author).unwrap();
        let db = Journal::open_db(data.path(), "votes", b"node", true).unwrap();
        let witness = open();
        let fence = witness.bind(&db, 4, b"node", true).unwrap();
        let before = witness.head().unwrap().unwrap();
        fence.write(&db, SchemaBatch::new(), &1u64).unwrap();
        let after = witness.head().unwrap().unwrap();
        assert_ne!(before, after);
        // Simulate interruption between the local batch and external write.
        witness.store(before).unwrap();
        assert!(fence
            .published::<()>(&db, || panic!("read before publication"))
            .is_err());
        drop(fence);
        drop(witness);
        let witness = open();
        let fence = witness.bind(&db, 4, b"node", false).unwrap();
        assert_eq!(witness.head().unwrap(), Some(after));
        assert_eq!(fence.published(&db, || Ok(1)).unwrap(), Some(1));
        let old = db.get::<Records>(&HEAD).unwrap().unwrap();
        fence.write(&db, SchemaBatch::new(), &2u64).unwrap();
        db.put::<Records>(&HEAD, &old).unwrap();
        assert!(witness.bind(&db, 4, b"node", false).is_err());
        assert!(fence.write(&db, SchemaBatch::new(), &3u64).is_err());
        let next = Journal::open_db(data.path(), "next", b"next", true).unwrap();
        assert!(witness.bind(&next, 6, b"next", true).is_err());
        witness.bind(&next, 5, b"next", true).unwrap();
        assert_eq!(
            fence
                .published::<()>(&db, || panic!("stale epoch"))
                .unwrap(),
            None
        );
        assert!(witness.bind(&db, 4, b"node", true).is_err());
        assert!(fence.write(&db, SchemaBatch::new(), &4u64).is_err());
    }
}
