//! `colossal dev` with the real engine, bundler and libraries, none of which knows that its model is made
//! up, and `colossal replay` of JavaScript. They need what `engine/build.js` and `npm run build` in `sdk`
//! make, and Node.

use std::env;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use rustix::process::Signal;

use crate::home::{Home, Outcome, write_program};
use crate::providers::Providers;

const AI_SDK: &str = include_str!("../../sdk/examples/writer.ts");
const ANTHROPIC: &str = r#"
import Anthropic from "@anthropic-ai/sdk";
import { agent } from "colossal";

const client = new Anthropic({ apiKey: "tool:anthropic" });

export default agent(async (content: string) => {
  const messages = [{ role: "user" as const, content }];
  const answer = await client.messages.create({ model: "claude-sonnet-5-6", max_tokens: 1000, messages });
  return answer.content.map((block) => (block.type === "text" ? block.text : "")).join("");
});
"#;
const LANGGRAPH: &str = r#"
import { ChatAnthropic } from "@langchain/anthropic";
import { END, MessagesAnnotation, START, StateGraph } from "@langchain/langgraph";
import { agent } from "colossal";

const model = new ChatAnthropic({ model: "claude-sonnet-5-6", apiKey: "tool:anthropic" });
const graph = new StateGraph(MessagesAnnotation)
  .addNode("think", async ({ messages }) => ({ messages: [await model.invoke(messages)] }))
  .addEdge(START, "think")
  .addEdge("think", END)
  .compile();

export default agent(async (content: string) => {
  const { messages } = await graph.invoke({ messages: [{ role: "user", content }] });
  return messages.at(-1)?.text ?? "";
});
"#;

fn repository(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(path)
}

/// All libraries of the engine's tests, and ours.
fn install(home: &Home) {
    let modules = home.path("node_modules");
    fs::create_dir_all(modules.join(".bin")).unwrap();
    for library in fs::read_dir(repository("engine/node_modules")).unwrap() {
        let library = library.unwrap();
        if library.file_name() != ".bin" {
            symlink(library.path(), modules.join(library.file_name())).unwrap();
        }
    }
    symlink(repository("sdk"), modules.join("colossal")).unwrap();
    let bundler = repository("sdk/dist/bundle/cli.js");
    let bundler = format!("#!/bin/sh\nexec node '{}' \"$@\"\n", bundler.display());
    write_program(&modules.join(".bin/colossal-bundle"), &bundler);
}

#[test]
#[ignore = "needs the engine, its libraries and Node"]
fn a_made_up_model_answers_whichever_library_asks() {
    let home = Home::new();
    home.take_real_engine();
    install(&home);
    fs::write(home.path("lines.txt"), "Hello there\n").unwrap();
    for (name, program) in [
        ("ai-sdk", AI_SDK),
        ("anthropic", ANTHROPIC),
        ("langgraph", LANGGRAPH),
    ] {
        let file = format!("{name}.ts");
        fs::write(home.path(&file), program).unwrap();
        let mut dev = home.colossal(&["dev", &file]);
        dev.env("PATH", env::var_os("PATH").unwrap());
        dev.stdin(Stdio::from(fs::File::open(home.path("lines.txt")).unwrap()));
        let outcome = Outcome::of(&mut dev);
        let expected = "I am a made-up model, and cost nothing. You said: \"Hello there\"";
        assert!(outcome.out.starts_with(expected), "{name}: {outcome:?}");
    }
}

/// Asks a model with the time and a random number in the request, naps, and keeps what it heard.
fn forgetful(providers: &Providers) -> String {
    let model = providers.model();
    format!(
        r#"
process.getBuiltinModule("colossal").agent(async (message, {{ state }}) => {{
  const body = JSON.stringify({{ message, at: Date.now(), chance: Math.random() }});
  const answer = await (await fetch("{model}", {{ method: "POST", body }})).text();
  await new Promise((wake) => setTimeout(wake, 20));
  state.list("heard").append([body, answer, Date.now(), crypto.randomUUID()]);
  return answer;
}});
"#
    )
}

#[test]
#[ignore = "needs the engine"]
fn what_javascript_did_comes_to_the_same_again() {
    const AGENTS: u64 = 20;
    const TURNS: u64 = 5;
    let providers = Providers::new();
    let mut home = Home::new();
    home.take_real_engine();
    home.init("shop");
    home.open_network("shop");
    home.serve("shop");
    home.write_shop(&providers);
    fs::write(home.path("assistant.js"), forgetful(&providers)).unwrap();
    home.run("apply shop.toml --yes").good();
    for turn in 0..TURNS {
        for agent in 0..AGENTS {
            let send = format!("send a{agent} {turn} --program assistant --wait 0");
            home.run(&send).good();
            providers.next_call().answer("\"well\"");
        }
    }
    for agent in 0..AGENTS {
        home.run_until(&format!("agent a{agent}"), "idle");
    }
    home.signal("shop", Signal::INT);
    assert_eq!(home.see_off("shop"), Some(0));
    let found = home.run("replay shop --json").json();
    println!("{found}");
    assert_eq!(found["different"], 0);
    // Each begins, hears from the model, and wakes up.
    assert_eq!(found["same"], 3 * AGENTS * TURNS);
}
