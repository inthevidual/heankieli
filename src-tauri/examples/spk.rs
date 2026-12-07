//! Developer tool: label the words of a Heänkieli project with the microphone
//! each comes from, using the app's code.
//!
//!     cargo run --release --example spk -- <media> <one-mic-per-channel audio> <project.json>
//!
//! Writes `spk` into each word of the project file and prints the turns.

use heankieli_lib::speakers;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 4 {
        eprintln!("usage: spk <media> <speaker audio> <project.json>");
        std::process::exit(2);
    }
    let mut proj: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&a[3]).unwrap()).unwrap();
    let words = proj["words"].as_array_mut().unwrap();
    let spans: Vec<speakers::Span> = words
        .iter()
        .map(|w| speakers::Span { start: w["start"].as_f64().unwrap(), end: w["end"].as_f64().unwrap() })
        .collect();
    let labels = speakers::speakers(&a[1], &a[2], &spans).unwrap_or_else(|e| {
        eprintln!("error: {e}");
        std::process::exit(1)
    });
    let (mut known, mut last) = (0, None);
    for (w, l) in words.iter_mut().zip(&labels) {
        let o = w.as_object_mut().unwrap();
        match l {
            Some(c) => {
                o.insert("spk".into(), (*c).into());
                known += 1;
                if last != Some(*c) {
                    eprintln!("{:7.2}  mic {}  {}", o["start"].as_f64().unwrap(), c + 1, o["text"].as_str().unwrap());
                    last = Some(*c);
                }
            }
            None => {
                o.remove("spk");
            }
        }
    }
    eprintln!("{known} of {} words labelled", labels.len());
    std::fs::write(&a[3], serde_json::to_string(&proj).unwrap()).unwrap();
}
