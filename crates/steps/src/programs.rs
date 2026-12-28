//! What a program begins with: a memory that a locked worker makes of its text, once on each
//! machine.
//!
//! The memory is a customer's, so nothing but its hash is looked at here. That has to be the one in
//! the program's row, which is what the machine that added the program came to. If that one had
//! another engine, this one makes the start anew, and the row is changed. A start that is lost
//! or damaged is made again, and jobs that need it wait meanwhile without holding up any other.

use std::collections::{BTreeMap, VecDeque};
use std::io;
use std::path::PathBuf;

use colossal_core::{BoundaryId, Build, CodeVersion, Digest, Micros, Prefix};
use colossal_worker::{End, Job, Limits, Start, Task};
use sha2::{Digest as _, Sha256};

use crate::steps::Ticket;

mod chore;
mod files;
mod loads;

use chore::{Found, Look, Outcome, Save, Work};
use files::{FileName, Files};
use loads::{Load, Loads};

pub(crate) use chore::Health;
pub use chore::{Chore, Did};

/// The starts whose files are open at once. The others are looked up again.
const MOST_OPEN: usize = 256;

/// What it may take to load a program. Loading isn't a step: a bundle with a tokenizer takes more
/// than a second and 130 MB.
const LOADING: Limits = Limits {
    memory: 256 << 20,
    time: Micros(10_000_000),
};

/// What the starts are made with, and where they are kept.
#[derive(Debug)]
pub struct Workshop {
    /// The hash of `engine.wasm`.
    pub engine: Digest,
    /// The start that has loaded nothing, as it came with the engine.
    pub blank: Start,
    /// Loaded before any program.
    pub adapter: String,
    /// A folder that belongs to this alone.
    pub folder: PathBuf,
    /// The bytes that the starts may take on disk. The one that was used last stays even if it
    /// takes more.
    pub most_bytes: u64,
}

/// Why a program has no start.
#[derive(Debug, thiserror::Error)]
pub enum Fault {
    /// The program doesn't load, in words for its author.
    #[error("{0}")]
    Program(String),
    #[error("the program begins with other memory here than where it was added")]
    OtherStart,
    #[error("the program's start can't be kept: {0}")]
    Files(#[from] io::Error),
    #[error("no worker could be started")]
    NoWorker,
    #[error("the program's start was damaged on this machine")]
    Damaged,
}

pub(crate) struct Programs {
    files: Files,
    blank: Start,
    adapter: String,
    /// The hash of the engine and the adapter, which is that of a file's name but for the program's
    /// text.
    hash: Sha256,
    ready: BTreeMap<CodeVersion, Ready>,
    makings: BTreeMap<MakingId, Making>,
    last: u64,
    chores: VecDeque<Chore>,
    loads: Loads,
}

struct Ready {
    made: Made,
    file: FileName,
    /// The number of the last use, among all programs'.
    used: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct MakingId(u64);

/// A start that isn't ready. One chore or one job for a worker is out for it at any time.
struct Making {
    owner: Owner,
    purpose: Purpose,
    stage: Stage,
}

/// Who has a program, and so whose time it takes to load it.
#[derive(Clone, Copy)]
pub(crate) struct Owner {
    pub(crate) boundary: BoundaryId,
    pub(crate) prefix: Prefix,
}

enum Purpose {
    /// These jobs wait for it.
    Run {
        code: CodeVersion,
        /// None if another engine made what its row knows, so that there is nothing to compare.
        start: Option<Digest>,
        jobs: Vec<Ticket>,
    },
    /// Its author wants to know whether it loads.
    Prepare(Ticket),
}

#[derive(Clone, Copy)]
enum Stage {
    /// Its file may be there.
    Looking,
    /// A worker makes it, now or when it is its turn.
    Loading(FileName),
    Saving,
}

/// What comes of a chore or of a worker's job.
pub(crate) enum News {
    /// These jobs can begin.
    Ready(Vec<Ticket>, Made),
    /// These jobs can't run on this machine.
    Lost(Vec<Ticket>, Fault),
    Prepared(Ticket, Result<Build, Fault>),
    /// What [`Programs::check`] has found.
    Checked(Ticket, Health),
}

/// A program as its row has it.
#[derive(Clone, Copy)]
pub(crate) struct Wanted {
    pub(crate) code: CodeVersion,
    pub(crate) owner: Owner,
    pub(crate) build: Build,
}

/// A program as this machine's engine has made it.
#[derive(Clone, Debug)]
pub(crate) struct Made {
    pub(crate) start: Start,
    pub(crate) build: Build,
}

impl Programs {
    pub(crate) fn open(workshop: Workshop, processors: usize) -> io::Result<Self> {
        let hash = Sha256::new()
            .chain_update(workshop.engine.0)
            .chain_update(Sha256::digest(&workshop.adapter));
        Ok(Self {
            files: Files::open(workshop.folder, workshop.most_bytes)?,
            blank: workshop.blank,
            adapter: workshop.adapter,
            hash,
            ready: BTreeMap::new(),
            makings: BTreeMap::new(),
            last: 0,
            chores: VecDeque::new(),
            loads: Loads::new(processors),
        })
    }

    fn engine(&self) -> Digest {
        Digest(self.hash.clone().finalize().into())
    }

    /// What the program's start has to be like here, if that can be known.
    fn known_start(&self, wanted: Wanted) -> Option<Digest> {
        let Build { engine, start } = wanted.build;
        (engine == self.engine()).then_some(start)
    }

    /// The program's start, if it is at hand.
    pub(crate) fn ready(&mut self, wanted: Wanted) -> Option<Made> {
        let known = self.known_start(wanted);
        self.last += 1;
        let ready = self.ready.get_mut(&wanted.code)?;
        if known.is_some_and(|start| start != ready.made.build.start) {
            // Another machine with the same engine came to something else since.
            self.ready.remove(&wanted.code);
            return None;
        }
        ready.used = self.last;
        self.files.touch(ready.file);
        Some(ready.made.clone())
    }

    /// Finds out whether what a job began from is damaged, for [`News::Checked`].
    pub(crate) fn check(&mut self, job: Ticket, start: Start) {
        self.chores.push_back(Chore(Work::Check(job, start)));
    }

    /// The program's start is damaged. The next job looks at the file and has it made again.
    pub(crate) fn lose(&mut self, code: CodeVersion) {
        self.ready.remove(&code);
    }

    /// Makes the start of a program for which it isn't [`Self::ready`], for [`News::Ready`].
    pub(crate) fn want(
        &mut self,
        wanted: Wanted,
        job: Ticket,
        text: impl FnOnce() -> io::Result<String>,
    ) -> io::Result<()> {
        for making in self.makings.values_mut() {
            if let Purpose::Run { code, jobs, .. } = &mut making.purpose
                && *code == wanted.code
            {
                jobs.push(job);
                return Ok(());
            }
        }
        let purpose = Purpose::Run {
            code: wanted.code,
            start: self.known_start(wanted),
            jobs: vec![job],
        };
        self.make(wanted.owner, purpose, text()?);
        Ok(())
    }

    /// Finds out whether a program loads, for [`News::Prepared`].
    pub(crate) fn prepare(&mut self, owner: Owner, text: String, ticket: Ticket) {
        self.make(owner, Purpose::Prepare(ticket), text);
    }

    fn make(&mut self, owner: Owner, purpose: Purpose, text: String) {
        self.last += 1;
        let id = MakingId(self.last);
        let start = purpose.start();
        self.makings.insert(
            id,
            Making {
                owner,
                purpose,
                stage: Stage::Looking,
            },
        );
        self.chores.push_back(Chore(Work::Look(Look {
            id,
            folder: self.files.folder().to_owned(),
            hash: self.hash.clone(),
            text,
            start,
        })));
    }

    pub(crate) fn has_chores(&self) -> bool {
        !self.chores.is_empty()
    }

    pub(crate) fn take_chore(&mut self) -> Option<Chore> {
        self.chores.pop_front()
    }

    pub(crate) fn did(&mut self, did: Did) -> Option<News> {
        match did.0 {
            Outcome::Looked {
                id,
                name,
                found: Some(found),
                ..
            } => self.end(id, Ok((name, found))),
            Outcome::Looked {
                id,
                name,
                text,
                found: None,
            } => {
                let making = self.makings.get_mut(&id)?;
                making.stage = Stage::Loading(name);
                let Owner { boundary, prefix } = making.owner;
                let job = Job {
                    boundary,
                    start: self.blank.clone(),
                    limits: LOADING,
                    task: Task::Load(vec![self.adapter.clone(), text]),
                };
                self.loads.push(Load {
                    id,
                    of: prefix,
                    job,
                });
                None
            }
            Outcome::Saved { id, name, saved } => self.end(id, saved.map(|found| (name, found))),
            Outcome::Removed => None,
            Outcome::Checked(ticket, health) => Some(News::Checked(ticket, health)),
        }
    }

    /// A worker has to do this, and [`Self::loaded`] has to hear of its end. To be asked again after each
    /// [`Self::did`] and [`Self::loaded`].
    pub(crate) fn next_load(&mut self) -> Option<(MakingId, Job)> {
        self.loads.next()
    }

    /// A worker is done with what [`Self::next_load`] asked for.
    pub(crate) fn loaded(&mut self, id: MakingId, end: End) -> Option<News> {
        let making = self.makings.get_mut(&id)?;
        let Stage::Loading(name) = making.stage else {
            return None;
        };
        let memory = match end {
            End::Loaded(memory) => memory,
            End::Crashed(crash) => return self.end(id, Err(Fault::Program(crash.to_string()))),
            End::NotRun => return self.end(id, Err(Fault::NoWorker)),
            End::Ran(_) | End::Diverged { .. } => {
                unreachable!("the pool ends a task with what the task is for")
            }
        };
        making.stage = Stage::Saving;
        self.chores.push_back(Chore(Work::Save(Save {
            id,
            folder: self.files.folder().to_owned(),
            name,
            memory,
            start: making.purpose.start(),
        })));
        None
    }

    fn end(&mut self, id: MakingId, made: Result<(FileName, Found), Fault>) -> Option<News> {
        let making = self.makings.remove(&id)?;
        self.loads.end(id);
        let engine = self.engine();
        let made = made.map(|(file, found)| {
            self.keep(file, found.bytes);
            let (start, build) = (
                found.start,
                Build {
                    engine,
                    start: found.digest,
                },
            );
            (file, Made { start, build })
        });
        Some(match (making.purpose, made) {
            (Purpose::Prepare(ticket), made) => {
                News::Prepared(ticket, made.map(|(_, made)| made.build))
            }
            (Purpose::Run { jobs, .. }, Err(fault)) => News::Lost(jobs, fault),
            (Purpose::Run { code, jobs, .. }, Ok((file, made))) => {
                self.last += 1;
                let ready = Ready {
                    made: made.clone(),
                    file,
                    used: self.last,
                };
                self.ready.insert(code, ready);
                self.close_surplus();
                News::Ready(jobs, made)
            }
        })
    }

    /// Counts the file, and lets others go for it. A job that still runs from one of those has it
    /// open.
    fn keep(&mut self, file: FileName, bytes: u64) {
        self.files.keep(file, bytes);
        for file in self.files.take_surplus() {
            self.ready.retain(|_, ready| ready.file != file);
            let path = file.path(self.files.folder());
            self.chores.push_back(Chore(Work::Remove(path)));
        }
    }

    fn close_surplus(&mut self) {
        while self.ready.len() > MOST_OPEN {
            let least = self.ready.iter().min_by_key(|(_, ready)| ready.used);
            let Some((&code, _)) = least else { break };
            self.ready.remove(&code);
        }
    }
}

impl Purpose {
    /// What the start has to be, if that is known.
    fn start(&self) -> Option<Digest> {
        match self {
            Self::Run { start, .. } => *start,
            Self::Prepare(_) => None,
        }
    }
}
