//! What people and programs hear over HTTP from servers with doors of their own.

mod agents;
mod app;
mod calls;
mod client;
mod cluster;
mod cost;
mod docs;
mod live;
mod messages;
mod people;
mod problems;
mod providers;
mod said;
mod script;
mod storm;
mod support;
mod tls;
mod town;
mod walls;

pub(crate) const TESTS: [&[super::Test]; 15] = [
    agents::TESTS,
    app::TESTS,
    calls::TESTS,
    cluster::TESTS,
    cost::TESTS,
    docs::TESTS,
    live::TESTS,
    messages::TESTS,
    people::TESTS,
    problems::TESTS,
    said::TESTS,
    storm::TESTS,
    support::TESTS,
    tls::TESTS,
    walls::TESTS,
];
