# HTTP

Everything that people and programs do with a cluster goes over HTTP with JSON: the command line, your
apps and anything else use the same addresses. Any machine of the cluster answers.

```sh
curl "https://colossal.example/v1/agents/anna/messages?wait=30" \
    -H "Authorization: Bearer $COLOSSAL_KEY" \
    -d '{"text": "Where is order 1077?", "program": "assistant"}'
```

A cluster speaks HTTP/1.1 and HTTP/2 over TLS 1.3. On a laptop it speaks plain HTTP/1.1 on 127.0.0.1.

The examples below run as a test, one after the other. In them, a first line such as `POST /v1/agents`
is the request, and the number after the empty line is the status of the answer.

- [Keys](#keys)
- [Places](#places)
- [Changes](#changes)
- [Messages and replies](#messages-and-replies)
- [Agents](#agents)
- [Programs](#programs)
- [Tools](#tools)
- [Boundaries](#boundaries)
- [People](#people)
- [What needs a person](#what-needs-a-person)
- [The cluster](#the-cluster)
- [Lists](#lists)
- [Errors](#errors)
- [Limits](#limits)

## Keys

Every request has a key: `Authorization: Bearer colossal_HOME_NUMBER_SECRET`. `HOME` is the boundary in
which its owner is at home, `NUMBER` is the owner, and `SECRET` has 256 random bits. The cluster keeps only
a hash of the secret. Keys all look like `colossal_[0-9]+_[0-9]+_[0-9a-f]{64}`, so that programs which
search for leaked ones find them. They don't belong in a browser or an app on a phone: whoever has one
can do all that its owner may.

```http
GET /v1/me

200
{"name": "first", "person": 0, "home": "", "rights": ["read", "write", "operate", "build", "rule"]}
```

A person or program has any of five rights, in their own boundary and everything inside it:

| Right | Allows |
|---|---|
| `read` | see what is inside |
| `write` | write to agents and answer them, and make one to write to |
| `operate` | hold, pause and resume, end a turn, agree to a call, and settle one of which nobody knows |
| `build` | programs, boundaries, another program for an agent, and the end of agents |
| `rule` | limits, tools, doors and people |

Without a key, with a wrong one, and with one that lacks the right, the answer is the same but for its
status: 401 or 403.

## Places

An address names things directly inside your own boundary. `?in=support/eu` names another place: the
boundary `eu` in the boundary `support` in yours. `?in=support/@anna` is the inside of the agent `anna`,
where the helpers are that she made. In a name, write `/` as `%2F`, and `@` as `%40` if it is the first
character. In an address, every name is one part of the path, with the same rule for `/`.

What you may not see looks as if it weren't there.

## Changes

A change is made once, however often it is sent, if it has an id: a [UUID of version
7](https://www.rfc-editor.org/rfc/rfc9562#name-uuid-version-7) in the header `Idempotency-Key`. If the
connection breaks, or the answer is `ask_again` or `broken`, the change may have been made or not. Send the
same request with the same id then, and keep the id if you hear `busy` the next time. An id is good for an hour. A request without one gets a new one, and the answer says it, in the same header and as
`id`.

`record` is the place of the change in the cluster's log. `?dry-run` says what would come of a change,
and changes nothing:

```http
PUT /v1/programs/assistant?dry-run
agent(({ message }) => "…")

200
{"id": "019b5a10-0c00-7000-8000-000000000001", "dry_run": true}
```

## Messages and replies

An agent needs a program, so put one first. Its text is the body.

```http
PUT /v1/programs/assistant
agent(({ message }) => "…")

200
{"id": "019b5a10-0c00-7000-8000-000000000002", "record": 201}
```

`POST /v1/agents/NAME/messages` writes to an agent. With `program`, the agent is made if there is none, with
these `limits` if there are some. `text` is any JSON, and the agent gets just that value: `"42"` is a string
to it, and `42` a number. The answer comes as soon as the message is saved:

```http
POST /v1/agents/anna/messages
{"text": "Where is order 1077?", "program": "assistant", "limits": {"day": "2.50"}}

202
{"id": "019b5a10-0c00-7000-8000-000000000003", "record": 202}
```

`GET /v1/requests/ID` tells what became of a request of yours. `?wait=30` waits up to 30 seconds for the
reply, and 60 at most. A message takes it too, and then answers with the reply itself.

```http
GET /v1/requests/019b5a10-0c00-7000-8000-000000000003?wait=30

200
{"id": "019b5a10-0c00-7000-8000-000000000003", "state": "answered", "reply": "It left on Monday."}
```

| `state` | Meaning |
|---|---|
| `waiting` | The turn that takes the message in isn't over. The status is 202 after a wait. |
| `answered` | With the `reply` |
| `failed` | The turn failed. `why` is `threw`, `broke` (a rule or a limit), `ended` (by a person), `outdated` (its version is gone) or `other_engine` (a new release of Colossal runs it differently), and `reason` is a sentence. |
| `put_aside` | Nobody will answer: a person ended the turn, or the agent ended. |
| `deleted` | The agent was deleted, and its reply with it. |
| `done` | It was no message, and was carried out. |

An hour after it was settled, a request is forgotten.

### Hear the reply as it is written

With `Accept: text/event-stream` the answer is a stream of
[events](https://html.spec.whatwg.org/multipage/server-sent-events.html). It takes the right `read` as
well, since it has what models say to the agent and not only the reply.

```http
POST /v1/agents/anna/messages
Accept: text/event-stream
{"text": "Summarize the week."}

200
event: request
data: {"id": "019b5a10-0c00-7000-8000-000000000004", "state": "waiting"}

event: text
data: {"call": "2.1.0", "attempt": 1, "tool": "claude", "text": "A quiet "}

event: text
data: {"call": "2.1.0", "attempt": 1, "tool": "claude", "text": "week."}

event: request
data: {"id": "019b5a10-0c00-7000-8000-000000000004", "state": "answered", "reply": "A quiet week."}
```

| Event | Meaning |
|---|---|
| `request` | How the request stands. The second one ends the stream. |
| `text` | What a model says, in parts. `call` tells calls apart: the turn, the step, and the place in the step. `attempt` counts how often the call was sent. |
| `raw` | The same from a tool that writes in none of the ways that we know: Anthropic's Messages, and OpenAI's Chat Completions and Responses. It is the text of the answer's body. |
| `again` | This call is sent once more, so forget what came of it. |
| `missed` | You were too slow, or came later, and something is missing. The reply at the end is whole. |
| `error` | The stream can't go on. The data is that of an [error](#errors). |

Every 15 seconds without an event comes a line with only a `:`. If the connection breaks, send the
message again under the same id, and the stream goes on. If a call has a higher `attempt` there than you had,
forget what came of it before. `missed` comes first if the stream begins in the middle of what a call says.

## Agents

```http
GET /v1/agents/anna

200
{
  "name": "anna", "program": "assistant", "state": "idle",
  "turn": 2, "inbox": 0, "failed_turns": 0, "agents": 0, "bytes": 0,
  "spent": {"day": "0.0125", "month": "0.0125", "all": "0.0125", "set_aside": "0.00"},
  "limits": {"day": "2.50"},
  "waits": []
}
```

`state` is `idle`, `running`, `waiting`, `held`, `stopped` (a boundary around it is paused) or `ended`. `inbox`
counts the messages that wait for the next turn, `agents` the living helpers inside it, and `set_aside` the
money for calls that aren't settled. Money is in dollars, as text, so that nothing is lost in
rounding.

An agent that is held has `held` too: `by_person`, `failed_turns`, `crashed` (a step ended its worker twice),
`diverged` (its turn asked for something else when it ran again) or `not_loaded` (its program doesn't load on this
release of Colossal).

`GET /v1/agents` lists them, without `waits`. `POST /v1/agents` makes one and fails if there is one with
this name, and else is the same as a message:

```http
POST /v1/agents?wait=1
{"name": "ben", "program": "assistant", "text": "Order more paper.", "limits": {}}

202
{"id": "019b5a10-0c00-7000-8000-000000000005", "state": "waiting"}
```

`/why` tells why an agent does nothing, in sentences for people, with the same as above for programs:

```http
GET /v1/agents/ben/why

200
{
  "because": ["Its turn is open and waits.", "It asks a person and waits for the answer to \"it\"."],
  "name": "ben", "program": "assistant", "state": "waiting",
  "turn": 1, "inbox": 0, "failed_turns": 0, "agents": 0, "bytes": 0,
  "spent": {"day": "0.00", "month": "0.00", "all": "0.00", "set_aside": "0.00"},
  "limits": {},
  "waits": [
    {
      "tag": "it", "until": 1782570600001, "for": "answer",
      "question": "8d1f0c5e2b7a4963-205-1-1-0-0", "text": "How many boxes?"
    }
  ],
  "refused": []
}
```

`waits` has the first waits of an agent, a hundred at most and fewer if they are long. `for` is `call`, `answer` (of a person), `message` or
`timer`. If a question takes more than 4 KB, `text` is a string with its start, and beside it stands `"cut": true`.
[All of it](#what-needs-a-person) is at `/v1/questions/`. A call has a `stage`: `asking` (a person has to agree), `ready`, `sent`, `paused` (until its next try) or `unknown`. `refused` has the
calls of the open turn that didn't go out, and `last_failed` a turn that failed lately.

```http
GET /v1/agents/anna/turns

200
{
  "items": [
    {"turn": 2, "state": "done", "reply": "A quiet week."},
    {"turn": 1, "state": "done", "reply": "It left on Monday."}
  ]
}
```

These are the last 20, or fewer if the replies are long, as far as they are kept: a reply for an hour, and a
failed turn for a week.

What an agent keeps are values and lists. What an open turn writes counts once the turn is done. Values,
items, replies and questions are any JSON, and you get it as the agent wrote it. If it cut a text in the middle
of a character, `�` stands for the half.

```http
POST /v1/agents/anna/messages?wait=30
{"text": "Remember that the color is green."}

200
{"id": "019b5a10-0c00-7000-8000-000000000006", "state": "answered", "reply": "I will."}
```

```http
GET /v1/agents/anna/values

200
{"items": [{"name": "color", "bytes": 7}]}
```

```http
GET /v1/agents/anna/values/color

200
{"name": "color", "value": "green"}
```

```http
GET /v1/agents/anna/lists

200
{"items": [{"name": "kept", "length": 1}]}
```

```http
GET /v1/agents/anna/lists/kept?from=0&limit=10

200
{"from": 0, "items": ["green"], "length": 1}
```

`GET /v1/agents/anna/events` is a stream like that of a message, about all turns of the agent. Instead of
`request` it has `agent`, with the same as `GET /v1/agents/anna`, at first and whenever that changes.

### Change an agent

`hold` keeps an agent from taking steps until someone resumes it. Messages still arrive.

```http
POST /v1/agents/anna/hold

200
{"id": "019b5a10-0c00-7000-8000-000000000007", "record": 207}
```

```http
POST /v1/agents/anna/resume

200
{"id": "019b5a10-0c00-7000-8000-000000000008", "record": 208}
```

`end-turn` ends a turn that is open, or puts aside the message that would begin it. It names the turn, so
that nobody ends another one than they saw:

```http
POST /v1/agents/ben/end-turn
{"turn": 1}

200
{"id": "019b5a10-0c00-7000-8000-000000000009", "record": 209}
```

An agent gets another program from its next turn on, and other limits at once:

```http
PUT /v1/agents/ben/program
{"program": "assistant"}

200
{"id": "019b5a10-0c00-7000-8000-000000000010", "record": 210}
```

```http
PUT /v1/agents/ben/limits
{"day": "1", "month": "20", "all": "100", "agents": 10, "bytes": 1000000, "steps": 5}

200
{"id": "019b5a10-0c00-7000-8000-000000000011", "record": 211}
```

Limits are for the agent and all that it makes: money for a day, a month and in all, the number of
agents, the bytes of what they keep, and their steps a second. One that is left out is no limit. `PUT` sets
all six.

`DELETE` ends an agent and its helpers:

```http
DELETE /v1/agents/ben

200
{"id": "019b5a10-0c00-7000-8000-000000000012", "record": 212}
```

## Programs

A program belongs to a boundary, and agents there and further inside may have it. To put one is to make a
new version, which every agent runs from its next turn on. The body is the text itself, up to 16 MB, and
not JSON.

```http
PUT /v1/programs/assistant
agent(({ message }) => "better")

200
{"id": "019b5a10-0c00-7000-8000-000000000013", "record": 213}
```

```http
GET /v1/programs

200
{"items": [{"name": "assistant", "version": 213, "agents": 1}]}
```

```http
GET /v1/programs/assistant

200
{
  "name": "assistant", "version": 213, "agents": 1,
  "versions": [
    {
      "version": 201, "goes": 1783780200002,
      "sha256": "a1ff3921174f00ce120c12f5971af441b8ef7970b985fd4e86a83b5323488837"
    },
    {"version": 213, "sha256": "49d265939cf15235bb28cce7ea8c52559dbf2846926e2736a1aa697e3cbe4c58"}
  ]
}
```

`versions` has the current one and at most the last 100. `sha256` is that of the version's text. If you put the
text that is current already, nothing changes, and there is no new version.

A version that isn't current goes after two weeks. Until then it can be made current again:

```http
PUT /v1/programs/assistant/current
{"version": 201}

200
{"id": "019b5a10-0c00-7000-8000-000000000014", "record": 214}
```

`DELETE /v1/programs/NAME` removes a program that no agent has:

```http
DELETE /v1/programs/assistant

409
{"error": {"code": "in_use", "message": "an agent has the program: assistant"}}
```

## Tools

An agent reaches the network only through the tools of its boundary. A tool is an address, below which
its calls may go, and the terms of these.

```http
PUT /v1/tools/bookings
{"address": "https://bookings.example/v1/", "sending": "once", "price": {"each": "0.0125"}}

200
{"id": "019b5a10-0c00-7000-8000-000000000015", "record": 215}
```

```http
GET /v1/tools/bookings

200
{
  "address": "https://bookings.example/v1/", "sending": "once", "price": {"each": "0.0125"},
  "answer_bytes": 1048576, "seconds": 3600, "ask_first": false
}
```

| Field | Meaning |
|---|---|
| `address` | `https://` with a path. A call may go there and below. |
| `key` | `{"name": "crm", "header": "x-api-key"}`: the boundary's key with this name goes along in this header. |
| `sending` | How often a call may go out: `once` (never a second time), `keyed` (again after a loss, with a key against doubles) or `repeat`. `once` if it is left out. |
| `price` | `{"each": "0.01"}` for every attempt, or `{"list": {"name": "shipped", "most": "2"}}` by the models' own prices, as they come with a release, and never more than `most` |
| `answer_bytes` | The longest answer. 1 MB if it is left out, and 8 MB at most. |
| `seconds` | The longest that a call may take, with all attempts, and with the time that a person takes to agree. An hour if it is left out. |
| `ask_first` | Whether [a person has to agree](#agree-to-a-call) to each request before it goes out |

`GET /v1/tools` has all of a boundary's tools by name: `tools` are its own, and `handed` those that it [was
handed](#tools-for-those-inside). There are a hundred at most.

A key can be put and removed, and never read again:

```http
PUT /v1/tool-keys/crm
{"key": "the-key-of-the-provider"}

200
{"id": "019b5a10-0c00-7000-8000-000000000016", "record": 1216}
```

```http
DELETE /v1/tool-keys/crm

200
{"id": "019b5a10-0c00-7000-8000-000000000017", "record": 1217}
```

```http
DELETE /v1/tools/bookings

200
{"id": "019b5a10-0c00-7000-8000-000000000018", "record": 216}
```

## Boundaries

A boundary keeps apart what is in it. [boundaries.md](design/boundaries.md) says what they are for.

```http
POST /v1/boundaries
{"name": "support", "limits": {"month": "500"}}

200
{"id": "019b5a10-0c00-7000-8000-000000000019", "record": 217}
```

`GET /v1/boundaries` lists those directly inside. Every address with `/v1/boundary` is about the one that
`?in=` names, or your own.

```http
GET /v1/boundary?in=support

200
{
  "name": "support", "state": "running", "privacy": "shared", "own_tools": false, "agents": 0, "bytes": 0,
  "spent": {"day": "0.00", "month": "0.00", "all": "0.00", "set_aside": "0.00"},
  "limits": {"month": "500.00"}
}
```

`agents` counts the living ones at all depths, and `spent` what they all spent. `state` is `running`, `paused`
or `ending`. If this boundary or one around it is paused, `paused` names the outermost of them, which has to go on
first: `{"in": "support"}`, `{}` for your own, or `{"in": ".."}` for one further out, which you can't name.

```http
PUT /v1/boundary/limits?in=support
{"day": "50", "month": "500"}

200
{"id": "019b5a10-0c00-7000-8000-000000000020", "record": 218}
```

While a boundary is paused, nothing inside takes a step or makes a call:

```http
POST /v1/boundary/pause?in=support

200
{"id": "019b5a10-0c00-7000-8000-000000000021", "record": 219}
```

```http
POST /v1/boundary/resume?in=support

200
{"id": "019b5a10-0c00-7000-8000-000000000022", "record": 220}
```

### Tools for those inside

A boundary has none of the tools of the one around it, until it is handed them by name:

```http
PUT /v1/tools/bookings
{"address": "https://bookings.example/v1/", "sending": "once", "price": {"each": "0.0125"}}

200
{"id": "019b5a10-0c00-7000-8000-000000000036", "record": 234}
```

```http
POST /v1/boundary/hand?in=support
{"tool": "bookings"}

200
{"id": "019b5a10-0c00-7000-8000-000000000037", "record": 235}
```

```http
GET /v1/tools?in=support

200
{
  "tools": {},
  "handed": {
    "bookings": {
      "tool": {
        "address": "https://bookings.example/v1/", "sending": "once", "price": {"each": "0.0125"},
        "answer_bytes": 1048576, "seconds": 3600, "ask_first": false
      }
    }
  }
}
```

If it can't be used, `why_not` says so in place of `tool`. What changes in a tool changes for everyone who
was handed it, and what is taken back is gone for all further inside too:

```http
POST /v1/boundary/take-back?in=support
{"tool": "bookings"}

200
{"id": "019b5a10-0c00-7000-8000-000000000038", "record": 236}
```

People who are at home in a boundary can bring tools of their own only while those around it allow it, with
`POST /v1/boundary/own-tools/allow` and `POST /v1/boundary/own-tools/forbid`. If it is forbidden, the tools
that they brought can't be used. `own_tools` of a boundary says how it is.

### Doors

Agents in a boundary may write to each other only through doors that are open. All are shut at first.

```http
POST /v1/boundary/doors/open
{"door": "between", "from": "@anna", "to": "support"}

200
{"id": "019b5a10-0c00-7000-8000-000000000023", "record": 221}
```

```http
GET /v1/boundary/doors

200
{"open": [{"door": "between", "from": "@anna", "to": "support"}]}
```

```http
POST /v1/boundary/doors/shut
{"door": "between", "from": "@anna", "to": "support"}

200
{"id": "019b5a10-0c00-7000-8000-000000000024", "record": 222}
```

| Door | Lets messages through |
|---|---|
| `{"door": "among"}` | between all that are directly inside, now and later |
| `{"door": "between", "from": "@anna", "to": "support"}` | from the agent `anna` to those in the boundary `support`, and not back |
| `{"door": "out", "from": "@anna"}` | from `anna` to the outside of the boundary |
| `{"door": "in", "to": "@anna"}` | from outside to `anna` |
| `{"door": "in", "to": "@anna", "from": "sales"}` | from there alone. `from` is a path from your own boundary, and `..` stands for something further out, which you can't name. |

### Private boundaries

A boundary can be put in the hands of two people who are at home in it and have every right. From then on
it is private: nobody above sees what is inside. They can still limit, pause and delete it.

Whoever adds a person without `secret_hash` sees their key, and could use it. So for a private boundary the
two draw their own secrets, and pass on only the hashes:

```sh
secret=$(openssl rand -hex 32)
printf %s "$secret" | openssl dgst -sha256
```

```http
POST /v1/people?in=support
{
  "name": "clara", "rights": ["read", "write", "operate", "build", "rule"],
  "secret_hash": "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"
}

200
{"id": "019b5a10-0c00-7000-8000-000000000025", "person": 223, "key": "colossal_222208_223_"}
```

Clara puts her secret behind this `key`, and nobody else ever had both. The same for Dan:

```http
POST /v1/people?in=support
{
  "name": "dan", "rights": ["read", "write", "operate", "build", "rule"],
  "secret_hash": "60303ae22b998861bce3b28f33eec1be758a213c86c93c076dbe9f558c11c752"
}

200
{"id": "019b5a10-0c00-7000-8000-000000000026", "person": 224, "key": "colossal_222208_224_"}
```

```http
POST /v1/boundary/entrust?in=support
{"people": [223, 224]}

200
{"id": "019b5a10-0c00-7000-8000-000000000027", "record": 225}
```

```http
GET /v1/agents?in=support

403
{"error": {"code": "private", "message": "the boundary is private: support", "in": "support"}}
```

Those inside may let the ones above read, with `POST /v1/boundary/show`, and end that with
`POST /v1/boundary/hide`. Whoever is above has to say each hour that they look, with `POST /v1/boundary/look`,
and those inside can see that they did.

Whoever provides a tool can read what is sent to it, and a program decides what happens to all that an
agent sees. So neither comes through a private wall until the people inside agree to it:

- **Tools.** In `GET /v1/tools`, a handed tool has `offered` until they accept it as it is there now:
  `{"owner": 0, "address": "https://bookings.example/v1/"}`, with the `key` that goes along if there is one.
  `owner` is the number of the boundary whose tool it is. They send just that back with
  `POST /v1/tools/bookings/accept`. If it has changed meanwhile, the answer is `other_tool`. Later changes
  are `offered` in the same way, and calls go on as before until then.
- **Programs.** `GET /v1/programs/assistant/offered` has the `version` that is current around the wall.
  `POST /v1/programs/assistant/take` with `{"version": 213}` makes a program of the boundary's own from it. A
  new version has to be taken in again.

`DELETE` ends everything in a boundary and deletes it:

```http
DELETE /v1/boundary?in=support

200
{"id": "019b5a10-0c00-7000-8000-000000000028", "record": 226}
```

## People

People and programs are the same to a cluster: each has a name, rights and a key. The key is shown once,
in the answer that adds them, unless they [drew their own](#private-boundaries). `?in=` says where they are
at home.

```http
POST /v1/people
{"name": "shop", "rights": ["write"]}

200
{
  "id": "019b5a10-0c00-7000-8000-000000000029", "person": 227,
  "key": "colossal_0_227_5f0b7c2e9d4a6183f5c0e7b2d9a4168355aa7c0e9b2d4f6183c5e0a7b9d2f418"
}
```

```http
GET /v1/people

200
{
  "items": [
    {"person": 0, "name": "first", "rights": ["read", "write", "operate", "build", "rule"]},
    {"person": 227, "name": "shop", "rights": ["write"]}
  ]
}
```

If the answer with a new key is lost, the same request says `key_shown`. Remove that person and add them
again. To take a key back is to remove its owner. Nobody can take back their own.

```http
DELETE /v1/people/227

200
{"id": "019b5a10-0c00-7000-8000-000000000030", "record": 228}
```

## What needs a person

`GET /v1/stuck` finds what goes on only when a person does something, in a boundary and at all depths
inside. `needs` is `answer` for a question, `decide` for a call that a person has to agree to, `settle` for
one of which nobody knows whether it happened, and `resume` for an agent that is `held`. The cluster looks through a part of the agents for each page, so go on
until there is no `next`, also after a page without `items`.

```http
POST /v1/agents/anna/messages
{"text": "Order more paper."}

202
{"id": "019b5a10-0c00-7000-8000-000000000031", "record": 229}
```

```http
GET /v1/stuck

200
{
  "items": [
    {
      "agent": "anna", "needs": "answer", "text": "How many boxes?", "until": 1782570600003,
      "question": "37c9a04e6d15b28f-202-4-1-0-0"
    }
  ]
}
```

One question is also there by its name, and always whole:

```http
GET /v1/questions/37c9a04e6d15b28f-202-4-1-0-0

200
{
  "agent": "anna", "needs": "answer", "text": "How many boxes?", "until": 1782570600003,
  "question": "37c9a04e6d15b28f-202-4-1-0-0"
}
```

The answer to it is any JSON, as in a message:

```http
POST /v1/questions/37c9a04e6d15b28f-202-4-1-0-0
{"text": "Two."}

200
{"id": "019b5a10-0c00-7000-8000-000000000032", "record": 230}
```

### Agree to a call

If its tool has `ask_first`, a call waits until a person agrees. `GET /v1/stuck` has the exact request, with
what cannot be shown as `�`, and the most that it can cost:

```json
{
  "agent": "anna", "needs": "decide", "tool": "bookings",
  "method": "POST", "address": "https://bookings.example/v1/book",
  "headers": [["content-type", "application/json"], ["accept", "*/*"], ["user-agent", "node"]],
  "body": "{\"table\": 4}",
  "most": "0.0125", "until": 1782570600003,
  "call": "37c9a04e6d15b28f-202-5-1-0-1",
  "request": "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"
}
```

`POST /v1/calls/37c9a04e6d15b28f-202-5-1-0-1/agree` with `{"request": "9f86…", "seconds": 600}` lets it go
out for the next ten minutes, or an hour if `seconds` is left out. After that someone has to agree again.
`POST /v1/calls/37c9a04e6d15b28f-202-5-1-0-1/refuse` with `{"request": "9f86…"}` ends it, and the agent's
code hears that a person said no. `request` is the hash of all that was shown, so nobody can agree to
anything else. Both take the right `operate`.

### Settle a call

A call that may go out only `once` isn't sent again when its answer is lost. Its agent waits until someone
finds out what happened, and says so:

```http
PUT /v1/tools/bookings
{"address": "https://bookings.example/v1/", "sending": "once", "price": {"each": "0.0125"}}

200
{"id": "019b5a10-0c00-7000-8000-000000000033", "record": 231}
```

```http
POST /v1/agents/anna/messages
{"text": "Book the usual table."}

202
{"id": "019b5a10-0c00-7000-8000-000000000034", "record": 232}
```

```http
GET /v1/stuck

200
{
  "items": [
    {
      "agent": "anna", "needs": "settle", "tool": "bookings", "address": "https://bookings.example/v1/book",
      "most": "0.0125", "since": 1782567000004,
      "call": "37c9a04e6d15b28f-202-5-1-0-1"
    }
  ]
}
```

One call is also there by its name, as long as it needs a person:

```http
GET /v1/calls/37c9a04e6d15b28f-202-5-1-0-1

200
{
  "agent": "anna", "needs": "settle", "tool": "bookings", "address": "https://bookings.example/v1/book",
  "most": "0.0125", "since": 1782567000004,
  "call": "37c9a04e6d15b28f-202-5-1-0-1"
}
```

```http
POST /v1/calls/37c9a04e6d15b28f-202-5-1-0-1
{"happened": true, "answer": "{\"table\": 4}", "cost": "0.0125"}

200
{"id": "019b5a10-0c00-7000-8000-000000000035", "record": 233}
```

`answer` is a text, which the agent's code gets as the body of the answer, and `cost` what was charged. If the call
didn't happen, send `{"happened": false, "cost": "0"}`.

## The cluster

These two are for people with the right `read` who are at home in the outermost boundary.

```http
GET /v1/cluster

200
{
  "machines": [
    {"machine": 1, "address": "10.0.0.1:7400", "role": "leads", "health": "well", "here": true},
    {"machine": 2, "address": "10.0.0.2:7400", "role": "follows", "health": "well", "here": false},
    {"machine": 3, "address": "10.0.0.3:7400", "role": "away", "here": false}
  ]
}
```

`here` is the machine that answered, and `address` where the others find each, which a machine that is alone
doesn't have. `health` is one of these:

| Health | Meaning |
|---|---|
| `well` | It can lead. |
| `workers_fail` | Even a small program of ours fails there, so another machine leads if it can. |
| `disk_full` | Its disk is nearly full. Another machine leads if it can, and while at least half of the disks or that of the one that leads are full, nothing new begins. |
| `leaving` | It was asked to end, as at an upgrade. Another machine leads if it can, and nothing new begins there. |
| `filling` | Its disk was empty, and it gets everything from the others. It can't lead before it has all, and until then no other machine should be stopped. |

A machine knows this of itself, and only the one that `leads` hears it from the others. So ask that one, and there
`health` is missing only for a machine that is `away`, and for all others in the first seconds of its lead. Any other
machine leaves out what it doesn't know.

`GET /metrics` has the numbers to watch, in the text format of
Prometheus. No customer is named in them. A number that isn't measured yet is left out.

| Metric | Meaning |
|---|---|
| `colossal_partitions_answering` | Partitions that answered within ten seconds |
| `colossal_message_to_step_seconds` | From a message to its step, the 99th percentile |
| `colossal_save_seconds` | To save a record on two machines, the 99th percentile |
| `colossal_agents_held` | Agents that wait until someone resumes them |
| `colossal_disk_days_left` | Until the disk is full |
| `colossal_restore_age_hours` | Since a backup was last restored as a test |
| `colossal_upload_lag_seconds` | Of the uploads of backups |

## Lists

A list comes in pages of up to 100 `items`, or fewer with `?limit=`. If there are more, `next` is there: ask
again with `?after=` and its text. A page may have fewer items than you asked for and still have a
`next`. Agents come in no particular order, and everything else by name or number.

## Errors

```http
GET /v1/agents/nobody?in=sales

404
{"error": {"code": "no_boundary", "message": "no such boundary: sales", "in": "sales"}}
```

`code` is for programs and never changes. `message` is a sentence for people, and `in` names the place that
it is about, if that isn't your own boundary.

A field or parameter that means nothing is an error, so that a typing mistake never changes nothing in
silence.

| Status | `code` | Meaning |
|---|---|---|
| 400 | `bad_request` | The address, a header or the body can't be read. |
| 400 | `bad_name` | A name has 1 to 256 bytes. |
| 400 | `bad_tool` | The tool's name or header can't be one, its answers are too long, or there is no such price list. |
| 400 | `bad_tool_key` | The key's name can't be one, or the key is empty or longer than 4 KB. |
| 400 | `bad_program` | The program's text doesn't run. The sentence says why. |
| 401, 403 | `denied` | There is no key, or it doesn't allow this. |
| 403 | `private` | Nobody above this boundary may do that inside. |
| 404 | `no_route` | There is nothing at this address. |
| 404 | `no_boundary`, `no_agent`, `no_program`, `no_version`, `no_tool`, `no_tool_key`, `no_value`, `no_person`, `no_request`, `no_call` | There is no such thing, or none that you may see. |
| 405 | `wrong_method` | The header `Allow` says which ones the address takes. |
| 408 | `too_slow` | The body didn't come in time. |
| 409 | `exists` | Another one has this name. |
| 409 | `name_meets` | The name can't be used, by a rare accident. Take another one. |
| 409 | `in_use` | An agent has the program. |
| 409 | `runs_others_programs` | Agents inside run a program from around the boundary, so it can't be private. Put the program into it first, and give it to them. |
| 409 | `other_tool` | The tool has changed since you looked. |
| 409 | `no_own_tools` | People who are at home there may not bring tools of their own. |
| 409 | `other_request` | The hash is that of another request than the one that waits. |
| 409 | `held`, `not_held` | The agent is held, or isn't. |
| 409 | `past` | The turn isn't the one that is open or next. |
| 409 | `wrong_state` | It can't be done as things are. |
| 409 | `not_inside` | A door is for things directly inside the boundary. |
| 409 | `made_by_agent` | An agent made the boundary, so people can't do this. |
| 409 | `own_key` | Nobody can take back their own key. |
| 409 | `not_in_charge` | Two people with every right have to be in charge of a private boundary. |
| 409 | `key_shown` | The person was added before, and the key was shown then. |
| 409 | `request_reused` | The id was used for another request. |
| 409 | `request_expired` | The id is over an hour old, or from the future. |
| 409 | `too_deep`, `too_many_agents`, `too_many_tools`, `too_many_tool_keys`, `no_room` | A limit is reached. The sentence says where. |
| 413 | `too_large` | The body, the message or the answer is too long. |
| 429 | `too_many` | Too many requests are under way from the keys of your [customer or client](#limits), or too many watch this agent. |
| 500 | `broken` | A fault of ours. Nobody can say whether something was done. |
| 503 | `busy` | Too much is under way. Nothing was done this time. |
| 503 | `ask_again` | Nobody can say now what became of it. Send it again under the same id. |
| 507 | `full` | The disks of the cluster are nearly full. Nothing new begins, but whatever ends or settles something still works. |

With 429 and 503, the header `Retry-After` says in how many seconds to try again.

## Limits

| What | At most | Beyond it |
|---|---|---|
| Connections to one machine | 20,000 | The one that has been idle for the longest ends. |
| Requests at once on one HTTP/2 connection | 100 | The next one waits. |
| Requests under way on one machine | 20,000 | `busy` |
| The same from all keys of one client | 15,000 | `too_many` |
| The same from all keys of one customer | 10,000 | `too_many` |
| Those who watch one agent on one machine | 100 | `too_many` |
| Time for a TLS handshake | 10 seconds | The connection ends. |
| Time until the head of a request is there, and between requests | 60 seconds | The connection ends. |
| Time for a body | 60 seconds | `too_slow` |
| Time in which nothing of an answer is taken | 30 seconds | The connection ends. |
| The head of a request | 16 KB and 64 headers | Status 431 |
| A body in JSON | 2 MB | `too_large` |
| A program | 16 MB | `too_large` |
| The JSON of a message, or of an answer to a question | 1 MB | `too_large` |
| Bodies and answers that are on their way on one machine | 256 MB | `busy`, or `ask_again` if there is no room for the answer |
| `?wait=` | 60 seconds | `bad_request` |
| Boundaries whose tools have calls under way on one machine | 500 | Calls to the tools of others wait until one of them has no more. |
| The same of one client | 250 | The same |
| The same of one customer | 125 | The same |

A client is a boundary right inside of the outermost one, with all that is in it, and a customer is one right inside of
a client. What is in a client but in none of its customers counts as a customer too, and the outermost boundary itself
as a client with one customer. So do all keys together that a machine hasn't looked up yet.
