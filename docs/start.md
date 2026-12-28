# Start here

From an empty directory to an agent that answers, and from there to three machines. You need a Mac, or
Linux with [kernel 6.8 or later](linux-checks.md#supported-kernels), and [Node.js](https://nodejs.org) 24
or later.

Version 0.2.0 isn't released yet, so for now you [build it yourself](#build-it-yourself). After that you
have the command `colossal`. `colossal --help` lists what it can do, and each command has a `--help` of its
own, with an example.

## Your first agent

```sh
mkdir hello
cd hello
colossal dev agent.ts
```

There is no `agent.ts` yet, so it asks whether to write a first one and to get the libraries for it with
npm. Press `y` and Enter. After some seconds you can type:

```text
In place of Anthropic, a made-up model answers, which costs nothing. With ANTHROPIC_API_KEY in the
environment, a real one does.
agent is ready. Write to it, or change agent.ts: what you save counts from your next message on.
> hello
```

The agent is a function in `agent.ts` that gets a message and returns a reply. Change it, save, and write
the next message. [The library's guide](../sdk/README.md) says what else it can do, and has more examples.

Between the messages you see each step of your program and each call that it made, with its cost. What it
logs with `console.log` is there too. Ctrl-C ends it. The next `colossal dev agent.ts` goes on with the
same talk. All of it is in the directory `.colossal`: delete that, and the agent has forgotten everything.
It holds secrets, so other people on your computer can't read it, and git doesn't see it.

### What a save does to a talk

- What the agent keeps stays, and so do the messages before.
- Your next message goes to the new version.
- A turn that is under way ends in the version in which it began, even if it waits for you or for a model
  at that moment. If it asked you something, answer as if nothing had happened.
- If the file has a mistake, you see where, and the version before stays.
- An agent that failed three times in a row is held. Saving lets it go on.

### A real model

With a key in the environment, the provider answers and is paid:

```sh
export ANTHROPIC_API_KEY=...
colossal dev agent.ts
```

Before your first message it says who is paid. All calls of a day together cost $1 at most. A call goes out
only if its longest answer could be paid, so tell your library how long an answer may be, as the first agent
does with `maxOutputTokens`. `OPENAI_API_KEY` works the same way.

To go without the key once, start it with `ANTHROPIC_API_KEY= colossal dev agent.ts`. Without the variable
the key is also deleted from `.colossal`. If a call was out when `dev` ended, it may go out once more just
before that, and be paid.

### Other tools

An agent reaches nothing but its tools. A call to anywhere else comes back as `the agent has no tool for
this address`. To allow it, write the address into a file, here `tools.toml`:

```toml
[tools.weather]
address = "https://api.open-meteo.com/v1/"
sending = "repeat"
price = { each = "0" }
```

`sending = "repeat"` says that it does no harm if a call goes out twice, as after a crash. Without it, a
call goes out once at most. Then, in a second terminal in the same directory:

```sh
colossal apply tools.toml --cluster dev
```

All other commands work there too, if you add `--cluster dev`.

## Three machines

Three machines go on if one of them is lost. They have to reach each other at the port that you choose, here
7300, and people and programs come in at port 7400. On your own computer, in the directory of the agent:

```sh
colossal init shop --machines 10.0.0.1:7300,10.0.0.2:7300,10.0.0.3:7300
```

This makes a directory for each machine, with its settings in `colossal.toml` and its secrets. It also
prints your key once. Your own commands know it already. Copy each directory to its machine, where `-p`
keeps the files secret:

```sh
scp -rp shop/1 10.0.0.1:shop
scp -rp shop/2 10.0.0.2:shop
scp -rp shop/3 10.0.0.3:shop
```

Then put the whole of `shop` into a safe place away from the machines, such as an encrypted disk. Nothing
else has a machine's own certificate and key, and [when a disk dies](keeping.md) you need them. Treat this
copy like a password: whoever has it can pass for your machines, and open the keys of your tools.

```sh
mv shop /path/to/a/safe/place
```

Then start each of them. This runs on the machines:

```sh
colossal doctor shop
colossal serve shop
```

`doctor` says what is missing on a machine, and `serve` runs it. Back on your computer:

```sh
colossal status
```

It says `All is well.` once all three run. Now write down what your agents may use, here in `shop.toml`:

```toml
[limits]
day = "5"

[programs]
agent = "agent.ts"

[keys]
anthropic = "ANTHROPIC_API_KEY"

[tools.anthropic]
address = "https://api.anthropic.com/"
key = { name = "anthropic", header = "x-api-key" }
sending = "repeat"
price = { list = { name = "shipped", most = "2" } }
```

The key itself is in no file: `apply` takes it from the variable that you name, or asks you for it.

```sh
colossal apply shop.toml
colossal send anna hello --program agent
```

`apply` shows what it is about to change, and asks. Apply the file again whenever it has changed.
[HTTP](http.md) says how your own app talks to the cluster.

### Keep a machine running

On Linux, systemd starts it with the computer and again if it ends. This goes into
`/etc/systemd/system/colossal.service`, with the paths and the user that you chose:

```ini
[Unit]
Description=Colossal
After=network-online.target
Wants=network-online.target

[Service]
User=colossal
ExecStart=/opt/colossal/colossal serve /home/colossal/shop
Restart=always
KillMode=mixed

[Install]
WantedBy=multi-user.target
```

`KillMode=mixed` matters. When it is asked to end, a machine first hands on what it leads and waits for calls
that are out. By default systemd would end the processes that make those calls at the same moment.

```sh
sudo systemctl enable --now colossal
```

### Logs

What your programs log goes to the standard output of the machine where the step ran, a line of JSON for
each. A step may log 64 KB, and what it logs beyond that is cut. If whoever reads the lines is too slow, some
are left out, and a line says how many. What the machine itself has to say goes to the standard error. With
systemd, `journalctl -u colossal` shows both.

## Build it yourself

This takes some minutes, and needs git, [rustup](https://rustup.rs) and Node.js. On a Mac it also needs the
Xcode command line tools and `brew install protobuf`. On Debian or Ubuntu it needs
`sudo apt install build-essential protobuf-compiler`.

```sh
git clone https://github.com/shamsu07/colossal.git
cd colossal
cargo build --release --workspace --bins
(cd engine && quickjs/build.sh && npm ci --ignore-scripts && node rig/strangers/fetch.js && node build.js)
(cd sdk && npm ci --ignore-scripts && npm pack)
```

`colossal` looks for its other parts where it is itself, so put them into one directory:

```sh
mkdir -p ~/colossal
cp target/release/colossal-next ~/colossal/colossal
cp target/release/worker target/release/gateway target/release/door ~/colossal
cp engine/target/engine.wasm engine/target/adapter.js ~/colossal
cp sdk/colossal-*.tgz ~/colossal/colossal.tgz
export PATH=~/colossal:$PATH
```
