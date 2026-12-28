# Roadmap

**0.1.0 is released. We are building 0.2.0,** which runs agents in JavaScript and TypeScript. It stands on the
foundations of the first release: the same log on disk and the same way of copying it. What an agent is, is new, so it
can't open what 0.1.0 wrote. [The design](design/kernel.md) says why and how, and
[boundaries](design/boundaries.md) says what separates agents from each other.

## Steps

Each step ends with something that runs and a test that can fail. [Section 9 of the design](design/kernel.md#9-the-build-order)
has the proof that each one needs, and what would stop us.

| Step | What works after it | State |
|---|---|---|
| 1. The turn holds | Agents with an `await` in the middle run again exactly; the rules of calls and money hold when a provider fails | [Proven on a Mac and on Linux](../engine/README.md#what-the-rig-found) |
| 2. A bad agent stops only itself | An agent that crashes is held, and the machine goes on | Started |
| 3. The new record | Named state, turns, timers, a million sleeping agents on a disk | Started |
| 4. TypeScript | `colossal dev`, frameworks unchanged, two model providers, MCP tools | Started: [the library](../sdk/README.md), and `colossal dev` on a Mac |
| 5. Door, walls, money, exit | **Release 0.2.0** on a laptop or three machines | Started: [a first agent and three machines](start.md) from a build of your own, and [HTTP](http.md) |
| 6. Programs stay in place | Frameworks at a fraction of the cost | |
| 7. Calls outlive the node | Upgrades without cutting off answers | |
| 8. Hands | Rented computers, paid by the second | |
| 9. Backup by itself | Proven every night | |
| 10. Machines come and go | A cluster that grows | |
| 11. A key for each boundary | Destroying it deletes everything it sealed | |
| 12. State in the bucket | A cluster that shrinks, sleepers for almost nothing | |

## Ready for production

We call a release ready for a kind of use only when all of its conditions are met. Each needs evidence in the
[measurements](measurements.md).

| Use | Conditions |
|---|---|
| A team that runs its own agents (from 0.2.0) | The proofs of steps 1 to 5. A week under load on three Linux machines without growing memory or queues. A machine lost and replaced under load, and a restore rehearsed. An upgrade from one release to the next. Two teams who ran real agents on it for a month. |
| Agents of people who don't trust each other | All of the above, and an attack on the walls by someone outside the project, with its findings fixed. A second person who can sign a security fix. |
| Large clusters | Steps 6 to 12, and a run at the size we name, on real machines. |
