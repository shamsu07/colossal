# When a disk dies, or all of them

Three machines each keep everything. If one of them is lost, the other two go on, and nothing that was saved is gone.
This page says how to bring the third one back, and how to be ready for the day when all three are gone.

## Before anything happens

`colossal init` makes a directory for each machine, with its settings, its certificates and the cluster's key. Keep one
copy of all of them in a safe place, away from the machines. Nothing else has these files. Without them, a machine whose
disk died can't come back, and nobody can open the keys of your tools any more.

Whoever has that copy can read what the machines say to each other and open the keys of your tools. Treat it like a
password.

## One disk died

The other two machines go on by themselves. Take your time, but not too much: if a second one is lost, the cluster
stands still.

1. Put in a new disk, or take another computer that has the same address.
2. Copy the machine's directory there from the safe place. Its `data` is empty, and that is right.
3. Start it:

   ```sh
   colossal serve shop/1
   ```

The machine finds its disk empty and gets everything from the others. Nothing has to be copied by hand, and the others
go on meanwhile. It says `this machine has all that the others have` when it is done. Until then `colossal status` calls
it "being filled". Wait for that before you touch another one.

All other machines have to run for this. If one is off, the empty machine waits and says so:
`Not heard of yet: machine 3`. Start that one, and it goes on.

**If the disk still works, but files on it are damaged,** stop the machine if it hasn't ended by itself, empty its
`data` directory, and start it as above. Empty the directory, but don't delete it: a machine without one doesn't start,
since the disk may only not be mounted.

## What a machine may start with

Either with the disk that it had last, or with an empty one. **Never with an older copy of its `data`, and never with an
older snapshot of a virtual machine.** Such a machine has forgotten what it told the others since, and can't know that
it has. Neither can they. Saved messages could be lost, and calls could go out twice, without anyone noticing.

## A backup, for the day when all are gone

A fire can take three machines at once, and a wrong command deletes the same things on all of them. Only a copy
somewhere else helps then. Make one as often as you can bear to lose what came after it:

1. Stop one machine, with Ctrl-C or as your system stops programs. The other two go on.
2. Copy what it keeps into a directory that isn't there yet:

   ```sh
   colossal backup shop/2 shop-copy
   ```

3. Start the machine again. It gets what it has missed from the others. Wait until `colossal status` says that all is
   well before you stop another one.
4. Bring the copy to another place.

It says when the last thing in the copy happened. If the machine had stopped by itself some days ago, that is some days
ago, too. If the command is interrupted, run it again.

If you have only one machine, nobody can reach your agents until it runs again.

**Keep the directories that `colossal init` made as well, but not beside the copy.** Whoever has the copy can read all
messages. The keys of your tools are in it, too, but only `cluster.key` opens them, and that file isn't in the copy.

The copy lacks the history that a machine keeps to go through old steps again. It isn't needed to go on.

## Is what the log says what really happened?

A machine keeps all that its agents were told and what they did then. If you doubt it, or want to be sure that nothing
an agent did was left to chance, let it run all their steps again:

1. Stop one machine, as for a backup.
2. Run its steps again, or only those of the agents with one name:

   ```sh
   colossal replay shop/2
   colossal replay shop/2 anna
   ```

3. Start the machine again.

Nothing goes out meanwhile: models and tools aren't called, and all answers come from the log. The machine's directory
stays as it is. The state is made anew in a folder of its own, which needs as much room as `state.redb` in the machine's
`data`, and is deleted at the end. Set `TMPDIR` if your folder for temporary files is too small.

It tells how many steps came to the same as before, how many it couldn't check and why, and shows each that came to
something else, with what it was then and what it is now. It ends with 1 if there is one, so that a script notices.

It needs the history from the first day on. A machine deletes the oldest when its disk gets full, and one that the
others filled, or that began with a backup, never had it. The command says so then. Try another machine. A backup has no
history at all.

## Two disks died at once

Then the machines wait, and say which ones have lost their files. They don't go on by themselves, because the one that
is left may lack the last messages that the other two had saved. Don't empty its disk: it is all that there is.
