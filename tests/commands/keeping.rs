//! What an operator sees when something is lost.

use std::fs;

use crate::home::Home;

#[test]
fn a_machine_with_an_empty_disk_says_whom_it_waits_for() {
    let mut home = Home::new();
    home.init_three("shop");
    home.begin("shop/1");
    home.begin("shop/2");
    home.wait_for("shop/1", "Not heard of yet: machine 3");
    home.begin("shop/3");
    for machine in ["shop/1", "shop/2", "shop/3"] {
        home.wait_for(machine, "Ready.");
    }
    home.run_until("status", "All is well.");

    home.kill("shop/1");
    let data = home.path("shop/1/data");
    fs::remove_dir_all(&data).unwrap();
    fs::create_dir(&data).unwrap();
    home.kill("shop/3");
    home.begin("shop/1");
    home.wait_for("shop/1", "Not heard of yet: machine 3");
    home.begin("shop/3");
    home.wait_for("shop/1", "this machine has all that the others have");
    home.run_until("status", "All is well.");
}
