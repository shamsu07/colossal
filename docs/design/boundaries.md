# Boundaries

Status: agreed on 25 December 2026. How the kernel checks these rules is in [the design](kernel.md#37-walls-people-and-keys),
and when they are built is in the [roadmap](../roadmap.md).

## The problem

Say someone runs Colossal as a cloud. Its clients must not see each other. Each client has customers, who must not see
each other either. A customer splits its agents into projects that may not talk. Then an agent in one project starts
helper agents, and wants to keep some of them apart. No fixed list of levels fits this.

## One kind of boundary

A boundary holds agents and other boundaries. Each has exactly one parent, so they form a tree:

```text
the cloud
├── client A
│   ├── customer 1
│   │   ├── project "sales"
│   │   │   ├── agent "writer"
│   │   │   └── agent "researcher"
│   │   │       ├── helper
│   │   │       └── boundary "unsafe pages"
│   │   │           └── reader
│   │   └── project "payroll"
│   └── customer 2
└── client B
```

This is all the kernel knows. "Client", "customer" and "project" are names that people give to levels, and someone who
runs Colossal for one company simply has fewer of them. An agent is a boundary too, so whatever it makes lives inside
it. The tree can be 16 levels deep.

## The rules

1. **Everything starts closed.** An agent can talk only to the agent that made it and to those it makes, until someone
   opens more.
2. **Every wall has two locks.** Whoever runs the boundary around it holds the outer one. Whoever runs the inside holds
   the inner one. A message passes only if both are open. Until a person is put in charge of a boundary, whoever made
   it holds both.
3. **Power only shrinks on the way down.** Limits, tools and rights can't grow, and what an agent uses counts for every
   boundary it is in. There is one exception: a person can add a tool with their own key, if every boundary above
   allows that. Those above can't use it.
4. **Stopping reaches everything inside.** To pause or delete a boundary does the same to all it holds.
5. **The inside is private.** Those above can limit, pause and delete a boundary, and see its totals. They can't read
   what is in it unless the person in charge lets them. That yes can be taken back, and each look is recorded.
6. **The kernel checks,** never an agent's code. Each change is a record that names who made it.

| The outer side sets | The inner side sets |
|---|---|
| Limits, and which tools it is given | Whether the agents inside can talk to each other |
| Whether it may make agents and boundaries, or add tools of its own | Which of them may send out through the wall |
| Which of its neighbours it may reach | Who may send in, and to whom |
| Pausing and deleting it | Tools of its own, with its own keys, and which of those handed down it accepts |
| | Whether those above may read what is inside |

So a team is a boundary with its inside open, and an isolated agent needs no setting at all.

**A tool that is handed down can listen.** Whoever provides a tool or a model's address reads what is sent to it. So a
private boundary sees the address, the key's name and the owner of each tool it was given, and accepts exactly those. If
the one above changes any of them, the change waits until the inside agrees, and calls go on as before until then. Code
from above runs inside only once the inside has taken in that very version. Taking a tool away needs no yes.

**A place to meet.** Agents of two clients would need seven yeses, one for each wall between them. Nobody will do that.
Instead someone above both makes a boundary to meet in, and each side sends an agent there.

**When a door closes,** messages that were already accepted are still delivered. Those that wait with their sender are
refused, and the sender is told. A call that has gone out can't be taken back.

**If nobody is left in charge** of a private boundary, it can be deleted but not opened. Setting one up asks for a
second person or a recovery key.

## Agents that make agents

An agent can add agents and boundaries inside itself without asking anyone, if it was given the right to make them.
That is safe because a new wall takes reach away and never adds any:

- **No extra reach.** What it makes has at most its own tools and rights. A helper's message to the outside has to pass
  the agent's wall first, and from there it can go only where the agent could.
- **No endless growth.** Everything it makes counts against its own limits and every limit above.
- **No way out.** It can't change or remove a wall around itself, and can't put anyone outside in charge of what it made.
- **No hiding.** Whoever may read the agent may also read what it made, and can pause or delete it. Only a person can be
  given the privacy of rule 5.
- **No leftovers.** Deleting an agent deletes what it made.

In the example, the researcher has to read web pages that may hold hostile instructions. It makes a reader without
tools, inside a boundary it keeps shut, so the reader can reach only the researcher. If a page tricks the reader, the
worst it can do is give the researcher a wrong answer.

## Who shares a process

A worker process runs the code of one boundary and one maker of code. An agent that breaks out of WebAssembly then
finds only its own boundary's data. Helpers share their agent's process while they run the same code. If an agent
brings new code, such as code a model wrote, that code gets a process of its own. A process is needed only while an
agent runs. WebAssembly alone isn't a wall against hostile code: one fault in the engine passes it.

## What it can't stop

- An agent that may talk to two sides can carry things from one to the other.
- Two projects that use the same outside account can meet there. They need separate accounts.
- Whoever writes an agent's code decides what it does with the data it sees. A boundary keeps a client's staff away from
  a customer's data, but not the client's code that handles it.
- Totals give something away. Whoever sees counts, sizes and times can guess what goes on inside.
- Whoever controls the machines can get at what is in their memory.
