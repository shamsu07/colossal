# When a disk dies

Three machines each keep everything. If one of them is lost, the other two go on, and nothing that was saved is gone.
This page says how to bring the third one back.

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
go on meanwhile. It says `this machine has all that the others have` when it is done. Until then `colossal status` may
call it "being filled", even though it says at the end that one machine may be lost: wait before you touch another one.

All other machines have to run for this. If one is off, the empty machine waits and says so:
`Not heard of yet: machine 3`. Start that one, and it goes on.

**If the disk still works, but files on it are damaged,** stop the machine if it hasn't ended by itself, empty its
`data` directory, and start it as above. Empty the directory, but don't delete it: a machine without one doesn't start,
since the disk may only not be mounted.

## What a machine may start with

Either with the disk that it had last, or with an empty one. **Never with an older copy of its `data`, and never with an
older snapshot of a virtual machine.** Such a machine has forgotten what it told the others since, and can't know that
it has. Neither can they. Saved messages could be lost, and calls could go out twice, without anyone noticing.

## Two disks died at once

Then the machines wait, and say which ones have lost their files. They don't go on by themselves, because the one that
is left may lack the last messages that the other two had saved. Don't empty its disk: it is all that there is.
