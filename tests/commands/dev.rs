//! `colossal dev`: a talk with an agent whose file changes meanwhile.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::process::{Command, Stdio};

use crate::home::{Home, Outcome, change, words};
use crate::providers::Providers;
use crate::script;
use crate::terminal::Terminal;

/// An agent in a file that needs no bundler, and a file with its tools.
fn with_agent(providers: &Providers) -> Home {
    let home = Home::new();
    fs::write(home.path("anna.js"), script::program(providers)).unwrap();
    let tools = format!(
        "[tools.bookings]\naddress = \"{}\"\nask_first = true\nprice = {{ each = \"0.0125\" }}\n",
        providers.bookings()
    );
    fs::write(home.path("tools.toml"), tools).unwrap();
    home
}

/// What a script hears that pipes these lines into the command.
fn pipe(home: &Home, lines: &str) -> Outcome {
    pipe_into(home, "dev anna.js", lines)
}

fn pipe_into(home: &Home, line: &str, lines: &str) -> Outcome {
    let file = home.path("lines.txt");
    fs::write(&file, lines).unwrap();
    let mut command = home.colossal(&words(line));
    command.stdin(Stdio::from(fs::File::open(file).unwrap()));
    Outcome::of(&mut command)
}

#[test]
fn an_agent_talks_with_its_author_and_changes_when_its_file_does() {
    let providers = Providers::new();
    let home = with_agent(&providers);
    let mut terminal = Terminal::new(&home, "dev anna.js");
    let begun = terminal.read_until("\n> ");
    assert!(begun.contains("a made-up model answers"), "{begun}");
    assert!(begun.contains("anna is ready"), "{begun}");
    terminal.type_line("hello");
    terminal.read_until("you said: hello\r\n");

    // The next line is the answer.
    terminal.type_line("ask How many?");
    terminal.read_until("    How many?");
    // A save doesn't take away what someone is about to answer.
    change(&home.path("anna.js"), "I will.", "I shall.");
    let saved = terminal.read_until("What it does now ends as it began.");
    assert!(saved.contains("from your next message on"), "{saved}");
    terminal.read_until("> ");
    terminal.type_line("seven");
    terminal.read_until("\nseven\r\n");
    terminal.type_line("keep name anna");
    terminal.read_until("\nI shall.\r\n");

    // It is held after three of these, and would keep the next message waiting.
    for _ in 0..3 {
        terminal.read_until("> ");
        terminal.type_line("throw");
        terminal.read_until("TypeError: x is undefined");
    }
    terminal.read_until("It goes on when you save anna.js or write to it.");
    terminal.type_line("hello again");
    terminal.read_until("you said: hello again\r\n");
    terminal.interrupt();
    let (code, text) = terminal.end();
    assert_eq!(code, 0, "{text}");
}

#[test]
fn a_reply_is_shown_even_if_the_question_was_asked_before_a_restart() {
    let providers = Providers::new();
    let home = with_agent(&providers);
    let mut terminal = Terminal::new(&home, "dev anna.js");
    terminal.read_until("> ");
    terminal.type_line("ask How many?");
    terminal.read_until("    How many?");
    terminal.read_until("> ");
    // This one waits until the turn is over.
    home.run("send anna hello --wait 0 --cluster dev").good();
    terminal.interrupt();
    assert_eq!(terminal.end().0, 0);
    let mut terminal = Terminal::new(&home, "dev anna.js");
    terminal.read_until("    How many?");
    terminal.read_until("> ");
    terminal.type_line("seven");
    terminal.read_until("\nseven\r\n");
    terminal.read_until("you said: hello\r\n");
    // Each of them is shown once, now and at the next start.
    terminal.type_line("hi");
    let said = terminal.read_until("you said: hi\r\n");
    assert!(!said.contains("you said: hello"), "{said}");
    terminal.interrupt();
    assert_eq!(terminal.end().0, 0);
    let mut terminal = Terminal::new(&home, "dev anna.js");
    terminal.read_until("> ");
    terminal.type_line("bye");
    let said = terminal.read_until("you said: bye\r\n");
    assert!(!said.contains("you said: hello"), "{said}");
}

#[test]
fn an_author_sees_a_call_and_agrees_to_it() {
    let providers = Providers::new();
    let home = with_agent(&providers);
    let mut terminal = Terminal::new(&home, "dev anna.js");
    terminal.read_until("> ");
    home.run("apply tools.toml --yes --cluster dev").good();
    terminal.type_line("book");
    let request = terminal.read_until("May it go out? [y/n] ");
    assert!(request.contains("{\"table\": 4}"), "{request}");
    terminal.type_line("what?");
    terminal.read_until("May it go out? [y/n] ");
    terminal.type_line("y");
    providers.next_call().answer("table 4");
    let call = terminal.read_until("answered 200");
    assert!(call.contains("bookings at "), "{call}");
    terminal.read_until("table 4");
    terminal.read_until("> ");
    terminal.type_line("book");
    terminal.read_until("May it go out? [y/n] ");
    terminal.type_line("n");
    terminal.read_until("> ");
}

#[test]
fn a_call_that_no_tool_allows_is_named_while_the_turn_goes_on() {
    let home = Home::new();
    let call =
        r#"{"call":{"tag":"it","method":"GET","url":"https://nobody.example/","headers":[]}}"#;
    let ask = r#"{"ask":{"tag":"why","question":"Why?","room":1000,"deadline":9999999999999}}"#;
    let open = |effects: &str| format!(r#"{{"status":"open","effects":[{effects}]}}"#);
    // It asks for both at once, and goes on waiting when the call comes to nothing.
    let rules = format!(
        "=\"ask\":{{\t\"body\":\"\t{}\n\"call\":{{\t\"code\":\"\t{}\n\"message\":{{\t\"body\":\"\t{}\n",
        r#"{"status":"done","result":"Thanks.","effects":[]}"#,
        open(""),
        open(&format!("{call},{ask}"))
    );
    fs::write(home.path("anna.js"), rules).unwrap();
    let mut terminal = Terminal::new(&home, "dev anna.js");
    terminal.read_until("> ");
    terminal.type_line("hello");
    let refused = "A call didn't go out: the agent has no tool for this address";
    terminal.read_until(refused);
    // That goes for all that happens on the way to a reply.
    terminal.type_line("so");
    let said = terminal.read_until("Thanks.");
    assert!(!said.contains(refused), "{said}");
}

#[test]
fn a_first_agent_is_written_and_its_libraries_are_fetched() {
    let providers = Providers::new();
    let home = Home::new();
    home.write_program_of(&providers);
    home.install_npm();
    let dev = |words: &[&str]| home.with_npm(words);
    let failure = Outcome::of(&mut dev(&["dev", "agent.ts"])).bad(2);
    assert!(failure.contains("--yes"), "{failure}");
    // What was missing is still missed the next time.
    fs::write(home.path("offline"), "").unwrap();
    let failure = Outcome::of(&mut dev(&["dev", "agent.ts", "--yes"])).bad(1);
    assert!(failure.contains("no network"), "{failure}");
    assert!(!home.path("agent.ts").exists());
    fs::remove_file(home.path("offline")).unwrap();

    let mut terminal = Terminal::start(dev(&["dev", "agent.ts"]));
    let question = terminal.read_until("[y/N] ");
    assert!(question.contains("There is no agent.ts"), "{question}");
    terminal.type_line("y");
    let said = terminal.read_until("\n> ");
    // Of the tools that it names, one is made up, one comes with a key, and one is the author's.
    for part in [
        "OPENAI_API_KEY is set",
        "[tools.crm]",
        "tools.toml --cluster dev",
    ] {
        assert!(said.contains(part), "{part}: {said}");
    }
    assert!(!said.contains("[tools.anthropic]"), "{said}");
    let first = fs::read_to_string(home.path("agent.ts")).unwrap();
    assert!(first.contains("export default agent("), "{first}");
    let npm = fs::read_to_string(home.path("npm.txt")).unwrap();
    assert!(npm.contains("--ignore-scripts"), "{npm}");
    assert!(npm.contains("/colossal.tgz ai@"), "{npm}");
    terminal.type_line("throw at x");
    terminal.read_until("TypeError");

    // A mistake leaves the version before.
    fs::write(home.path("mistake"), "").unwrap();
    fs::write(home.path("agent.ts"), "a mistake").unwrap();
    terminal.read_until("agent.ts:1:1: a mistake");
    terminal.read_until("> ");
    terminal.type_line("hello");
    terminal.read_until("you said: hello");
    fs::remove_file(home.path("mistake")).unwrap();

    // Only here a model may be made up.
    let bundled = || fs::read_to_string(home.path("bundled.txt")).unwrap();
    assert!(bundled().contains("--instead https://api.anthropic.com=tool:anthropic"));
    fs::remove_file(home.path("bundled.txt")).unwrap();
    fs::write(home.path("shop.toml"), "[programs]\nagent = \"agent.ts\"\n").unwrap();
    home.run("deploy agent.ts --cluster dev").good();
    home.run("apply shop.toml --yes --cluster dev").good();
    let bundled = bundled();
    assert_eq!(
        bundled
            .lines()
            .filter(|it| it.starts_with("agent.ts"))
            .count(),
        2
    );
    assert!(!bundled.contains("--instead"), "{bundled}");
}

#[test]
fn a_script_gets_only_the_replies() {
    let providers = Providers::new();
    let home = with_agent(&providers);
    let outcome = pipe(&home, "hello\nkeep name anna\n");
    assert!(outcome.error.contains("step 1"), "{outcome:?}");
    assert_eq!(outcome.good(), "you said: hello\nI will.\n");
    let outcome = pipe_into(&home, "dev anna.js --json", "hello\n");
    assert_eq!(outcome.json()["reply"], "you said: hello");
    let outcome = pipe(&home, "throw\nhello again\n");
    assert_eq!(outcome.code, 7, "{outcome:?}");
    assert_eq!(outcome.out, "you said: hello again\n");
    let outcome = pipe_into(&home, "dev nothing.js", "hello\n");
    assert_eq!(outcome.code, 7, "{outcome:?}");
    let outcome = pipe(&home, "ask How many?\n");
    assert_eq!(outcome.code, 8, "{outcome:?}");
}

#[test]
fn a_key_stays_only_as_long_as_the_environment_has_it() {
    let providers = Providers::new();
    let home = with_agent(&providers);
    fs::write(
        home.path("keys.toml"),
        "[limits]\nday = \"1\"\n\n[keys]\nanthropic = \"KEY\"\n",
    )
    .unwrap();
    // The plan has the key if it isn't there, and the limit if there is another one.
    let is_there = || {
        let plan = home.run("apply keys.toml --dry-run --cluster dev --json");
        plan.json()["changes"].as_array().unwrap().is_empty()
    };
    let mut dev = home.colossal(&["dev", "anna.js"]);
    dev.env("ANTHROPIC_API_KEY", "sk-ant-secret");
    let mut terminal = Terminal::start(dev);
    let said = terminal.read_until("> ");
    for part in [
        "Anthropic is paid",
        "$1.00 a day at most",
        "ANTHROPIC_API_KEY= colossal dev anna.js",
    ] {
        assert!(said.contains(part), "{said}");
    }
    assert!(!said.contains("sk-ant"), "{said}");
    assert!(is_there());
    let limits = home.run("apply keys.toml --dry-run --cluster dev").good();
    assert!(limits.contains("tool anthropic"), "{limits}");
    // Someone else's cluster stays the one that commands talk to.
    home.run("agents").bad(1);
    let failure = home.run("dev anna.js").bad(1);
    assert!(failure.contains("in another window"), "{failure}");
    terminal.interrupt();
    assert_eq!(terminal.end().0, 0);

    let mut terminal = Terminal::new(&home, "dev anna.js");
    let said = terminal.read_until("> ");
    assert!(said.contains("a made-up model answers"), "{said}");
    assert!(!is_there());
}

#[test]
fn its_directory_is_for_nobody_else_and_not_for_git() {
    let home = with_agent(&Providers::new());
    pipe(&home, "").good();
    let folder = home.path(".colossal");
    let mode = fs::metadata(&folder).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700);
    let git = |arguments: &[&str]| {
        let mut git = Command::new("git");
        git.current_dir(folder.parent().unwrap()).args(arguments);
        Outcome::of(&mut git).good()
    };
    git(&["init", "--quiet"]);
    let status = git(&["status", "--porcelain"]);
    assert!(status.contains("anna.js"), "{status}");
    assert!(!status.contains(".colossal"), "{status}");
}
