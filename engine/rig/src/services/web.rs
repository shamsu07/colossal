//! What the strangers' agents ask of the web: pages from Firecrawl, and flights from Duffel.

use rand_chacha::ChaCha20Rng;
use rand_chacha::rand_core::Rng;
use serde_json::{Value, json};

use super::brain::words;
use super::json_answer;
use crate::Result;
use crate::protocol::Answer;

fn pages(random: &mut ChaCha20Rng) -> Vec<Value> {
    (0..=random.next_u32() % 5)
        .map(|_| {
            json!({
                "url": format!("https://www.example.com/{}/?utm_source=x", random.next_u32() % 50),
                "title": words(20, random), "description": words(80, random), "markdown": words(900, random),
            })
        })
        .collect()
}

/// The first interface of Firecrawl gives a list, the second a list for each kind of source.
pub(crate) fn search(is_first: bool, random: &mut ChaCha20Rng) -> Result<Answer> {
    let pages = pages(random);
    let data = if is_first {
        json!(pages)
    } else {
        json!({"web": pages})
    };
    json_answer(&json!({"success": true, "data": data}))
}

fn flight(id: &str, random: &mut ChaCha20Rng) -> Value {
    let price = 60 + random.next_u32() % 300;
    let hour = 6 + random.next_u32() % 12;
    json!({
        "id": id, "total_currency": "GBP", "base_currency": "GBP", "tax_currency": "GBP",
        "base_amount": format!("{price}.10"), "tax_amount": "20.25", "total_amount": format!("{}.35", price + 20),
        "expires_at": "2026-12-26T00:00:00Z",
        "passengers": [{"id": "pas_1", "type": "adult"}],
        "slices": [{"segments": [{
            "marketing_carrier": {"iata_code": "BA"}, "marketing_carrier_flight_number": "430",
            "origin": {"iata_code": "LHR"}, "destination": {"iata_code": "AMS"}, "duration": "PT1H20M",
            "departing_at": format!("2027-01-08T{hour:02}:05:00"),
            "arriving_at": format!("2027-01-08T{:02}:25:00", hour + 2),
        }]}],
    })
}

/// An offer, a list of offers, or an order, by what the path ends with.
pub(crate) fn flights(path: &str, random: &mut ChaCha20Rng) -> Result<Answer> {
    let data = if path.contains("/offer_requests") {
        let offers: Vec<_> = (0..=random.next_u32() % 6)
            .map(|number| flight(&format!("off_{number}"), random))
            .collect();
        json!({"id": "orq_1", "offers": offers})
    } else {
        let mut order = flight("ord_1", random);
        order["booking_reference"] = "RZPNX8".into();
        order
    };
    json_answer(&json!({"data": data}))
}
