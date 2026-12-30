//! All that can be asked over HTTP. Each route is a line in a table, and `docs/http.md` has each of
//! them with an example.
#![expect(
    clippy::unnecessary_wraps,
    reason = "all routes in the table are read the same way"
)]

use colossal_core::Name;
use hyper::Method;

use crate::ask::{Change, Question};
use crate::name::decode;
use crate::problem::{Code, Problem};

use super::form::Form;

mod agents;
mod boundaries;
mod programs;
#[cfg(test)]
mod tests;

use agents as a;
use boundaries as b;
use programs as p;

pub(super) type Read<T> = fn(&mut Form) -> Result<T, Problem>;

#[derive(Clone, Copy)]
pub(super) enum Route {
    /// Changes nothing.
    Question(Read<Question>),
    /// Without a body.
    Change(Read<Change>),
    /// With a body in JSON.
    Json(Read<Change>),
    /// With a body that is a program's text.
    Text(Read<Change>),
}

use Route::{Change as Plain, Json, Question as Get, Text};

const GET: Method = Method::GET;
const PUT: Method = Method::PUT;
const POST: Method = Method::POST;
const DELETE: Method = Method::DELETE;

/// A `*` stands for a name.
#[rustfmt::skip]
pub(super) const ROUTES: &[(Method, &str, Route)] = &[
    (POST, "/v1/agents/*/messages", Json(a::message)),
    (GET, "/v1/requests/*", Get(a::request)),

    (GET, "/v1/agents", Get(a::list)),
    (POST, "/v1/agents", Json(a::make)),
    (GET, "/v1/agents/*", Get(a::one)),
    (DELETE, "/v1/agents/*", Plain(a::end)),
    (GET, "/v1/agents/*/why", Get(a::why)),
    (GET, "/v1/agents/*/turns", Get(a::turns)),
    (GET, "/v1/agents/*/events", Get(a::watch)),
    (GET, "/v1/agents/*/values", Get(a::values)),
    (GET, "/v1/agents/*/values/*", Get(a::value)),
    (GET, "/v1/agents/*/lists", Get(a::lists)),
    (GET, "/v1/agents/*/lists/*", Get(a::items)),
    (POST, "/v1/agents/*/hold", Plain(a::hold)),
    (POST, "/v1/agents/*/resume", Plain(a::resume)),
    (POST, "/v1/agents/*/end-turn", Json(a::end_turn)),
    (PUT, "/v1/agents/*/program", Json(a::program)),
    (PUT, "/v1/agents/*/limits", Json(a::limits)),

    (GET, "/v1/programs", Get(p::list)),
    (GET, "/v1/programs/*", Get(p::one)),
    (PUT, "/v1/programs/*", Text(p::put)),
    (DELETE, "/v1/programs/*", Plain(p::remove)),
    (PUT, "/v1/programs/*/current", Json(p::use_version)),
    (GET, "/v1/programs/*/offered", Get(p::offered)),
    (POST, "/v1/programs/*/take", Json(p::take)),

    (GET, "/v1/tools", Get(p::tools)),
    (GET, "/v1/tools/*", Get(p::tool)),
    (PUT, "/v1/tools/*", Json(p::put_tool)),
    (DELETE, "/v1/tools/*", Plain(p::remove_tool)),
    (POST, "/v1/tools/*/accept", Json(p::accept_tool)),
    (PUT, "/v1/tool-keys/*", Json(p::put_key)),
    (DELETE, "/v1/tool-keys/*", Plain(p::remove_key)),

    (GET, "/v1/boundaries", Get(b::list)),
    (POST, "/v1/boundaries", Json(b::make)),
    (GET, "/v1/boundary", Get(b::one)),
    (DELETE, "/v1/boundary", Plain(b::delete)),
    (PUT, "/v1/boundary/limits", Json(b::limits)),
    (POST, "/v1/boundary/pause", Plain(b::pause)),
    (POST, "/v1/boundary/resume", Plain(b::resume)),
    (GET, "/v1/boundary/doors", Get(b::doors)),
    (POST, "/v1/boundary/doors/open", Json(b::open_door)),
    (POST, "/v1/boundary/doors/shut", Json(b::shut_door)),
    (POST, "/v1/boundary/hand", Json(b::hand)),
    (POST, "/v1/boundary/take-back", Json(b::take_back)),
    (POST, "/v1/boundary/own-tools/allow", Plain(b::allow_own_tools)),
    (POST, "/v1/boundary/own-tools/forbid", Plain(b::forbid_own_tools)),
    (POST, "/v1/boundary/entrust", Json(b::entrust)),
    (POST, "/v1/boundary/show", Plain(b::show)),
    (POST, "/v1/boundary/hide", Plain(b::hide)),
    (POST, "/v1/boundary/look", Plain(b::look)),

    (GET, "/v1/me", Get(b::me)),
    (GET, "/v1/people", Get(b::people)),
    (POST, "/v1/people", Json(b::add_person)),
    (DELETE, "/v1/people/*", Plain(b::remove_person)),

    (GET, "/v1/stuck", Get(b::stuck)),
    (GET, "/v1/questions/*", Get(a::asked)),
    (POST, "/v1/questions/*", Json(a::answer)),
    (GET, "/v1/calls/*", Get(a::called)),
    (POST, "/v1/calls/*/agree", Json(a::agree)),
    (POST, "/v1/calls/*/refuse", Json(a::refuse)),
    (POST, "/v1/calls/*", Json(a::settle)),

    (GET, "/v1/cluster", Get(b::cluster)),
    (GET, "/metrics", Get(b::metrics)),
];

/// The route for a path, and the names in it.
pub(super) fn find(method: &Method, path: &str) -> Result<(Route, Vec<Name>), Problem> {
    let mut routes = ROUTES
        .iter()
        .filter(|(its_method, _, _)| its_method == method);
    let found = routes.find_map(|(_, pattern, route)| Some((route, names(pattern, path)?)));
    if let Some((route, names)) = found {
        let names = names.into_iter().map(|name| decode(name).map(Name));
        let names = names
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| Problem::bad_request("the path has a % without two digits after it"))?;
        return Ok((*route, names));
    }
    let methods = methods(path);
    if methods.is_empty() {
        return Err(Problem::new(
            Code::NoRoute,
            "there is nothing at this address",
        ));
    }
    let message = format!("this address takes {methods}");
    Err(Problem::new(Code::WrongMethod, message))
}

/// Those that a path takes, as the header `Allow` has them.
pub(super) fn methods(path: &str) -> String {
    let routes = ROUTES
        .iter()
        .filter(|(_, pattern, _)| names(pattern, path).is_some());
    let methods: Vec<&str> = routes.map(|(method, _, _)| method.as_str()).collect();
    methods.join(", ")
}

/// The parts of the path in the places of the `*`, or None if it doesn't fit.
fn names<'a>(pattern: &str, path: &'a str) -> Option<Vec<&'a str>> {
    let mut names = Vec::new();
    let mut parts = path.split('/');
    for right in pattern.split('/') {
        let part = parts.next()?;
        if right == "*" && !part.is_empty() {
            names.push(part);
        } else if right != part {
            return None;
        }
    }
    parts.next().is_none().then_some(names)
}
