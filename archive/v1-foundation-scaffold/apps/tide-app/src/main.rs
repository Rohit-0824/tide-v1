use tide_core::ExecutionMode;

fn main() {
    let mode = ExecutionMode::default();
    assert!(mode.is_paper_only());
    println!("TIDE foundation ready; execution mode: {mode:?}.");
}
