# Offline backup and restore

Use the same build for the CLI and its sibling `colossal-worker`. Run these
commands as the owner of a stopped node in trusted directories. Give each
command a **new destination**, outside its source, with an existing parent.
Keep the original data, binary, Wasm files, tenant mapping, topology and
provider records until recovery is verified.

## What the formats support

| Source | Supported operation |
| --- | --- |
| Shared journal `COLWAL\0\x03`, redb 5 checkpoints | Reopen with the same identity and execution profile. Back up and restore a complete node. |
| Shared journal `COLWAL\0\x02` | As above. Opening rewrites it as `\x03`, which older builds refuse. Keep a backup for rollback. |
| Histories bound to profile 1 or 2, the earlier worker rules | Keep the exact original binary, Wasm and tenant mapping. Profile 2 changed history and state limits, and profile 3 what a history counts. No automatic conversion is available. |
| Backup `COLBAK\0\x01` | Restore to a new directory. The backup alone cannot serve as a node. |
| Per-partition journals, shared journal v1, missing metadata, other versions or a standalone `Runtime` | No automated conversion. Retain the matching binary and original directory. |

The WAL version covers the header, frame layout and record encodings.
Its header binds a random journal ID, node ID, voter set, partition depth
and optional standalone prefix. Each store binds that journal ID, partition
and applied index in the transaction that wrote its data. Unknown record
tags fail decoding. A newer writer can introduce a tag an older reader
doesn't know. Do not mix releases, downgrade a live directory or change
depth, members or agent code as part of a restore.

The journal format version and execution profile are independent. A copy of
a journal keeps the profile its agents were bound to. Replay that copy with the
original build. Moving bound histories to a later profile requires an explicit
offline migration and replay checks before accepting traffic. Never
replace a revision digest to force an upgrade.

For future changes, keep the [fixtures](../crates/log/src/journal/tests/layout.rs) readable, assign
fresh record tags and test old histories against the new reader. Any
incompatible encoding requires a new format version, an explicit converter
and a rollback rehearsal on a copy. A new execution profile also needs
replay evidence for its agents.

## What a step adds to the log

A call's result is written once, when it arrives. The step that resumes with it adds the time and
random seed it ran with, and what it did. If it makes another call, the log holds only what the
request adds to the invocation's longest one so far, as long as the two begin alike. A chat or tool
loop that sends its model the whole conversation each time therefore costs about the
conversation's own size, and a snapshot holds that request whole.

## Journal writer

The TCP server hands each batch to one of three writer threads, so up to three sync at once.
They start at least 333 µs apart. An input that arrives during a sync then waits for part of
it, rather than for all of it and then for its own. Batches count as durable in the order they
started. A power cut can keep a later one and lose an earlier one: opening then drops both, and
neither was acknowledged.

Two batches in one page wait for each other, so every batch fills whole 4 KiB pages of its own.
Linux can also cache many neighbouring pages as one large folio, with the same effect. The zeros
that batches overwrite therefore leave the page cache as soon as they are on disk.

A batch goes alone if the file must first grow or be rewritten, or if it installs a leader's
store. The writer then has exclusive ownership of the locked journal. It completes the sync or
rewrite, and activates the new store before returning the batch.

Another thread writes and syncs what a compaction relies on: the group's store, with the snapshot its
log will start from, and the entries it will trim, which go to the archive. The group goes on
committing, applying and serving meanwhile. Once both are durable, the group trims its log in
its next journal batch, which records only the snapshot's position. The store keeps the older
snapshot until that batch is durable. The same thread prepares the store of an incoming
snapshot. A failure on any thread stops the whole node. The embedded APIs complete these
operations one after the other.

Each snapshot has a checksum, and a damaged one stops the node or the backup that reads it. Agents'
rows have none of their own. redb checks its pages only when it recovers a store that wasn't closed,
so damage to a row at rest can go unnoticed.

The journal's file ends in zeros, which later batches overwrite, so that a sync has only data
to write. Opening, backup and replay read as far as the zeros.

Overwriting still changes the file's modification time, and ext4 records that in a journal of its
own. Mount the volume with `lazytime`, which keeps such changes in memory. It has [no effect on what
survives a power cut](measurements.md#three-machines-on-aws), and commits get a little faster.

Once a TCP server's journal has reached 4 MiB, that thread also prepares the file that will take its
place: 64 MiB of zeros at `journal.next`, 256 KiB to a sync. When the journal has used up its own
zeros and at most half of it is live, the next batch's sync writes the live frames over the start of
that file and renames it over the journal. Until the rename the old file is whole. If the next file
isn't ready or more than half is live, the sync adds 4 MiB of zeros to the file it has, and takes
longer. The embedded APIs always do that. A `journal.next` left by a stopped node is cleared before
its next use, and backups leave it out.

A power cut can leave the last batches without some of their 512-byte sectors. Opening drops
everything from the first damaged frame on, which loses nothing acknowledged, since that batch's
sync never returned. Every batch begins with a mark that says how much before it was synced, and a
rewritten file ends with one. Damage to what a mark says was synced stops the node and leaves the
file as it was, as does damage that no missing sector explains. This relies on a drive that writes
each 512-byte sector whole and keeps what it has synced. If the drive loses a sector it had synced
at the very end of the log, opening takes that for a power cut and drops acknowledged entries.

The event loop polls these threads alongside sockets and worker pipes. A leader sends new entries to
its followers at once, even while every writer is busy. The loop tracks the Raft updates and replies
submitted by each group. A completion cannot release a later vote or append that still
needs a write, or whose batch started later. Even if both followers acknowledge first, the leader
waits for local durability and application before acknowledging that input. Tests [hold the writer
at sync](../src/node/server/persistence_tests.rs) to exercise this ordering.

A follower that installs a snapshot lends its store until its journal batch is durable.
It defers incoming Raft messages within its [read budget](limits.md), and its ticks,
until the new store is live. Other groups keep running. Every batch still waits for
the ones before it, and all threads share the drive. A stalled device can therefore
delay commits across the node. The TCP thread still reads the stores and decodes incoming
snapshot blocks. It leaves writing to them to the checkpoint thread, since a write waits
too once the drive is far enough behind.

## History on disk

The entries that compaction trims go to `journal.archive`, which has a directory of segments for each
partition. A segment is followed by a new one once it has reached 64 MiB. Recovery needs only the
journal and the stores. Offline replay needs the archive too, from entry 1. By default nothing
deletes it, so it grows until the disk is full, which stops the node.

`colossal node ... --keep-history GIB` sets the most history a node keeps, and embedders call
`Node::keep_history`. The bound counts the archive's segments, and not the journal or the stores. It
is divided evenly between the partitions, and a busy partition can't use what a quiet one leaves.
When a partition starts a segment, it deletes its oldest ones until the rest leave 64 MiB of its
share for the new one. Three things follow:

- The segment being written always stays, so a share under 64 MiB doesn't hold. With 16 partitions,
  1 GiB is just enough for one segment each.
- A partition can pass its share by the last batch of entries written to a segment.
- A new bound takes effect in each partition at its first compaction after the restart, since that
  starts a segment. An idle partition keeps what it has.

Segments go whole and in order, and each deletion is synced before the next. A crash in between
leaves a history that starts later, never one with a hole.

**Leave the option off on one node** if you want to replay, and give that node the disk for it. Every
node archives the same log, so one whole history is enough. A node that has installed a peer snapshot
has a gap of its own, so check with a replay that the node you chose has every entry.

## Peer snapshot recovery

Upgrade all voters together. The TCP snapshot protocol now streams store rows
separately from Raft metadata. Older peer frames cannot install a snapshot on
this server.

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

3. Replay all registered agents with their original templates, from a node
   that keeps [all its history](#history-on-disk). Treat a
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
from the first archived entry through every snapshot. Where that isn't
entry 1, `colossal backup` prints the partition and the entry its history
starts from. That is normal under `--keep-history`, and for a follower
that installed a snapshot before it had archived anything. Without either,
segments have been lost: the copy recovers, but look for the cause.
Interrupted compaction can leave
a complete or partial append beyond an archive segment's required entries.
Backup and replay accept these bytes only when they exactly match the
subsequent segments or live journal. Both reject conflicting overlaps,
even when each frame passes its own checksum. Missing required entries stop
replay at the first gap. A gap after the first archived entry, or a
compacted log with no archive at all, also prevents a backup. A follower
which installed a snapshot can have either and fail this check. Do not fabricate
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

Both commands sync staged files and directories and publish by an
atomic rename that refuses to replace an existing destination. A crash
can leave a private `.colossal-*` staging directory. Never start it.
If a directory sync fails after rename, the destination can already exist.
Keep it isolated and repeat verification with a fresh destination.
