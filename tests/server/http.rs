//! What people and programs hear over HTTP from servers with doors of their own.

mod agents;
mod calls;
mod client;
mod docs;
mod live;
mod messages;
mod people;
mod problems;
mod providers;
mod script;
mod storm;
mod tls;
mod town;
mod walls;

pub(crate) const TESTS: [&[super::Test]; 10] = [
    agents::TESTS,
    calls::TESTS,
    docs::TESTS,
    live::TESTS,
    messages::TESTS,
    people::TESTS,
    problems::TESTS,
    storm::TESTS,
    tls::TESTS,
    walls::TESTS,
];
