//! A keeper whose server is the test, which says which rows a read gets and what a submission comes to.

use std::fs::{self, Permissions};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt as _;
use std::sync::Arc;

use colossal_core::testing::scripts::TOP;
use colossal_core::{Limits, Time, find_boundary};
use colossal_door::{Change, Part, Path};
use tempfile::TempDir;

use super::super::super::handle::Question;
use super::super::super::inbox::{Inbox, News as ServerNews};
use super::super::super::seal::Seal;
use super::super::testing::World;
use super::*;

struct Desk {
    keeper: Keeper,
    news: Receiver<News>,
    server: Inbox,
    world: World,
    _folder: TempDir,
}

/// What the desk wants of the server.
#[derive(Debug, PartialEq)]
enum Asks {
    Read(Age),
    /// To write into the boundary with this number.
    Message(BoundaryId),
}

impl Desk {
    fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let program = folder.path().join("door");
        fs::write(&program, "#!/bin/sh\nexec cat <&0 >/dev/null\n").unwrap();
        fs::set_permissions(&program, Permissions::from_mode(0o700)).unwrap();
        let seal = folder.path().join("seal");
        fs::write(&seal, [1; 32]).unwrap();
        let (server, post) = Inbox::new().unwrap();
        let seal = Arc::new(Seal::read(&seal).unwrap());
        let (own, news) = super::super::post();
        let setup = Setup {
            program,
            socket: TcpListener::bind("127.0.0.1:0").unwrap(),
            identity: None,
        };
        Self {
            keeper: Keeper::new(own, Handle { post, seal }, setup),
            news,
            server,
            world: World::new(folder.path()),
            _folder: folder,
        }
    }

    fn boundary(&self, name: &str) -> BoundaryId {
        let found = find_boundary(self.world.rows(), TOP, &name.into());
        found.unwrap().unwrap()
    }

    /// The first person writes to an agent in this boundary.
    fn write(&mut self, place: &str) {
        let what = What::Change {
            id: RequestName::new(Time(1), 1),
            change: Change::Message {
                agent: "anna".into(),
                text: "\"hello\"".into(),
                otherwise_make: None,
            },
            how: How::Make,
        };
        let ask = Ask {
            signature: self.world.visitor().signature(),
            place: Path(vec![Part::Boundary(place.into())]),
            what,
        };
        assert!(self.keeper.doorway.asked(1, 1));
        self.keeper.ask(AskId { door: 1, number: 1 }, ask);
    }

    /// What the server is asked next. It lets a read see the rows as they are now, and refuses a message.
    fn next(&mut self) -> Option<Asks> {
        self.keeper.tend();
        let ServerNews::Asked(question) = self.server.take().pop()? else {
            panic!("the server hears only questions");
        };
        let asks = match question {
            Question::Read(age, then) => {
                then(Some(self.world.rows()));
                Asks::Read(age)
            }
            Question::Submit(submission, then) => {
                then(colossal_node::Answer::Refused(Refusal::NoBoundary));
                let Command::Message { boundary, .. } = submission.command else {
                    panic!("it isn't a message");
                };
                Asks::Message(boundary)
            }
        };
        self.keeper.hear(self.news.try_recv().unwrap());
        Some(asks)
    }
}

#[test]
fn a_refusal_counts_only_if_the_message_was_planned_with_current_rows() {
    let mut desk = Desk::new();
    let home = desk.boundary("home");
    desk.write("home");
    assert_eq!(desk.next(), Some(Asks::Read(Age::Here)));
    assert_eq!(desk.next(), Some(Asks::Message(home)));
    assert_eq!(desk.next(), Some(Asks::Read(Age::Current)));
    assert_eq!(desk.next(), Some(Asks::Message(home)));
    // For the words of the refusal.
    assert_eq!(desk.next(), Some(Asks::Read(Age::Current)));
    assert_eq!(desk.next(), None);
}

#[test]
fn a_boundary_that_this_machine_has_not_heard_of_is_looked_for_in_current_rows() {
    let mut desk = Desk::new();
    desk.write("shop");
    assert_eq!(desk.next(), Some(Asks::Read(Age::Here)));
    desk.world.outside(Command::MakeBoundary {
        parent: TOP,
        name: "shop".into(),
        limits: Limits::NONE,
    });
    let shop = desk.boundary("shop");
    assert_eq!(desk.next(), Some(Asks::Read(Age::Current)));
    assert_eq!(desk.next(), Some(Asks::Message(shop)));
}
