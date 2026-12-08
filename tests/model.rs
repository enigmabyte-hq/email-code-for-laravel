//! Model-based tests: random sequences of sends, guesses, link opens, waits and purges must leave
//! the engine and the reference model in agreement at every step.

mod common;

use email_code_for_laravel::{Engine, MemoryStore};
use proptest::prelude::*;

fn block_on<T>(future: impl Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(future)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2000))]

    #[test]
    fn the_engine_agrees_with_the_model(policy in common::policies(), steps in common::steps()) {
        let engine = Engine::new(MemoryStore::new(), common::hasher(), policy).unwrap();

        block_on(common::play(&engine, &steps)).map_err(TestCaseError::fail)?;
    }
}
