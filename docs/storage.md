# Offline backup, restore and migration

Use the same build for the CLI and its sibling `colossal-worker`. Run these
commands as the owner of a stopped node in trusted directories. Give each
command a **new destination**, outside its source, with an existing parent.
Keep the original data, binary, Wasm files, tenant mapping, topology and
provider records until recovery is verified.

## What the formats support

| Source | Supported operation |
| --- | --- |
| Shared journal `COLWAL\0\x02`, redb 5 checkpoints | Reopen with the same identity and execution profile. Back up and restore a complete node. |
| Profile 1 histories bound to the earlier worker rules | Keep the exact original binary, Wasm and tenant mapping. Profile 2 changes history and state limits. No automatic conversion is available. |
| Backup `COLBAK\0\x01` | Restore to a new directory. The backup alone cannot serve as a node. |
| Per-partition journals from `ea1b801` | Import a compacted single-voter deployment under the conditions below. |
| Shared journal v1, missing metadata, other versions or a standalone `Runtime` | No automated conversion. Retain the matching binary and original directory. |

The WAL version covers the header, frame layout and record encodings.
Its header binds a random journal ID, node ID, voter set, partition depth
and optional standalone prefix. Each store binds that journal ID, partition
and applied index in the transaction that wrote its data. Unknown record
tags fail decoding. A newer writer can introduce a tag an older reader
doesn't know. Do not mix releases, downgrade a live directory or change
depth, members or agent code as part of a restore.

The journal format version and execution profile are independent. A copy of
a profile 1 journal retains its original bindings. Replay that copy with the
original build. Moving bound histories to profile 2 requires an explicit
offline migration and replay checks before accepting traffic. This release's
`migrate-single` only imports the unbound per-partition format. Never replace
a revision digest to force an upgrade.

For future changes, keep the [v2 fixture](../src/journal/tests.rs) readable, assign
fresh record tags and test old histories against the new reader. Any
incompatible encoding requires a new format version, an explicit converter
and a rollback rehearsal on a copy. A new execution profile also needs
replay evidence for its agents.

## Journal writer

The TCP server gives one writer thread exclusive ownership of the locked journal
for each batch. The writer syncs any required store checkpoints, archives trimmed
entries, writes the journal and completes its sync or rewrite. It activates any
newly installed store before returning the batch. A failure stops the whole node.
The embedded APIs still complete these operations synchronously.

The event loop polls the writer alongside sockets and worker pipes. It tracks
the Raft updates and replies submitted by each group. A completion cannot
release a later vote or append that still needs a write. Even if both followers
acknowledge first, the leader waits for local durability and application before
acknowledging that input. Tests [hold the writer at sync](../src/node/server/persistence_tests.rs)
to exercise this ordering.

Ordinary appends leave each store available. During compaction or installation,
the writer also owns the affected store. That group defers incoming Raft
messages within its [read budget](limits.md), ticks, state reads and new work
until its store returns. Other groups keep running. New durable batches still
share one writer. A stalled device can therefore delay commits across the node.
Normal store reads, buffered updates and decoding incoming snapshot blocks
still run on the TCP thread.

## Peer snapshot recovery

Upgrade all voters together. The TCP snapshot protocol now streams store rows
separately from Raft metadata. Older peer frames cannot install a snapshot on
this server. The on-disk journal still uses the existing checkpoint format.

A follower writes an incoming snapshot to a fresh `.colossal-*.receiving`
file in the node directory. Only after verification and Raft acceptance does it
sync the checkpoint, rename it to `.ready` and sync the directory. The journal
then records a base requiring that checkpoint. After journal sync, the node
atomically replaces the live store and syncs its directory before acknowledging.

On restart the node locks and syncs the recovered journal and directory first.
It discards incomplete transfers and prepared checkpoints ahead of the journal.
It promotes a prepared checkpoint matching the journal identity, group and
required index. Invalid checkpoints stop recovery. Preserve these files with
the node directory after a crash. A pending replacement blocks offline backup
until normal recovery finishes. A snapshot restores current state and cannot
fill gaps in the replay archive.

## Recovery drill

1. Stop new requests and external dispatch. Resolve outstanding provider
   operations or preserve their evidence for reconciliation. Record the
   last acknowledged request IDs and application-level checks for every
   partition. Quiesce and stop the cluster before taking a recovery set.
2. For each node, back up the complete stopped directory, then restore
   into an isolated location. The example shows one node of depth 0
   with agent 1 belonging to tenant 1.

   ```sh
   colossal backup node-1 backup-1
   colossal restore backup-1 drill-1
   colossal replay drill-1/journal 0 1:1:tally.wasm
   ```

3. Replay all registered agents with their original templates. Treat a
   gap, mismatch, unverified tail or zero steps as incomplete evidence.
   A saved commit can lag the live quorum. Compare with the other stopped
   replicas and the captured acknowledgements before accepting the result.
4. Start the restored set on an isolated network with the original voter
   IDs and membership. Keep providers disabled. Verify quorum reads against
   the recorded state and retry a recent keyed input using the same
   principal, tenant and transport mode. Check that its effects appear
   once. Restart and verify the same state again.
5. Before cutover, fence all previous writers and dispatchers. Reconcile
   any external action since the backup and account for acknowledged input
   outside the recovery point. Never rejoin a stale copy as a voter in a
   newer live cluster. A reverted voter could vote twice in one term.
   Restore all members of one known recovery set together.

Backup takes the journal's exclusive lock. Both backup and restore check
the staged bytes against the source and validate every checkpoint. After
an abrupt stop, redb can require recovery before it can read a checkpoint.
In that case the verifier recovers a disposable copy of one store at a time.
Allow additional space for the largest store and its recovery writes. The
source, backup and restored files retain their original bytes. The first
normal open of the restored node will perform recovery again. A failed
recovery or a mismatched journal, partition or applied index stops publication.

Backup requires decodable WAL and archive entries and continuous history
through every snapshot. Interrupted compaction can leave
a complete or partial append beyond an archive segment's required entries.
Backup and replay accept these bytes only when they exactly match the
subsequent segments or live journal. Both reject conflicting overlaps,
even when each frame passes its own checksum. Missing required entries stop
replay at the first gap and prevent a backup. A follower which installed a
snapshot can lack earlier history and fail this check. Do not fabricate
segments or silently drop such a voter from a recovery set. Preserve all
original data and resolve the history gap before relying on this procedure.
For a torn tail, preserve the original first and use normal recovery on a
separate copy with the matching binary.

The backup contains `journal.backup`, every `partition-*.store` and the
archive segments. It excludes modules, credentials and configuration.
Protect all of these separately. The 40-byte `backup.sha256` contains the
eight-byte version and a SHA-256 digest over that version followed by each
logical path and file, both prefixed by a little-endian 64-bit byte count.
The order is `journal`, then each partition's store and its segments in
numeric order. The checksum detects accidental damage. It provides neither
authentication nor encryption. Restore checks both the source bytes and
the staged copy.

All three commands sync staged files and directories and publish by an
atomic rename that refuses to replace an existing destination. A crash
can leave a private `.colossal-*` staging directory. Never start it.
If a directory sync fails after rename, the destination can already exist.
Keep it isolated and repeat verification with a fresh destination.

## Legacy single-voter import

```sh
colossal migrate-single legacy-1 migrated-1 1 0 1:1:tally.wasm
colossal backup migrated-1 migrated-backup
colossal restore migrated-backup migrated-drill
colossal replay migrated-drill/journal 0 1:1:tally.wasm
```

The old writer took no lock. Use a stopped, immutable copy. Every partition
must have a compacted snapshot naming exactly the supplied voter, the
matching hard state, contiguous archives from entry 1, a complete live
tail, a readable old store and at least one reproducible step. The importer
accepts up to 100,000 entries and 64 MiB of log, hard state and archives per
partition. It refuses inter-partition traffic and unresolved calls.

The importer runs an election in the isolated single-voter copy. Once every
partition has committed in its new term, the importer syncs Raft's pending
commit index. It rereads each journal and refuses publication if any entry
remains unconfirmed. This check uses the new voter's actual commit. Replay
alone cannot establish the previous deployment's acknowledgement history.

The old snapshot lacks revision bindings and strong request digests.
The importer rebuilds them from the original log and the operator's tenant
and module mapping. Replay checks all recorded steps without contacting
providers. The sole voter then wins an isolated election to commit any tail
and rebuild the store. Every rebuilt key and value must match the old store.
Matching behavior cannot prove the provenance of an unversioned module or
tenant. Verify both against deployment records.

Legacy request IDs have no client principal. Resolve every outstanding
client request before switching to [mutual TLS](transport.md). A TLS retry
of a plaintext request has a different key and can apply the event twice.

Rollback is safe before new traffic or dispatch only. Keep the new set
offline and return to the untouched original binary and directory. Once
the new set has accepted work, account for its log and external effects
before switching back.
