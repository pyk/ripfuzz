//! Handlers taking Solidity enums must receive valid variant indices so calls
//! reach the handler body instead of reverting in the ABI decoder.

use alloy_dyn_abi::{DynSolValue, JsonAbiExt};
use fastrand::Rng;

use ripfuzz::compilers::solc::{Solc, SolcOutput};
use ripfuzz::evm::{Chain, ChainConfig, Transaction};
use ripfuzz::tester::{Call, Corpus, TestHarness};

const VERSION: &str = "0.8.36";
const DIR: &str = "fixtures/tester/handler-input";
const VARIANTS: usize = 2;

/// Compile the fixture into a temporary out directory.
fn solc_output() -> SolcOutput {
    let tmp = tempfile::tempdir().unwrap();
    Solc::new()
        .with_version(VERSION)
        .with_target(format!("{DIR}/HarnessWithEnumInput.sol"))
        .with_out(tmp.path().join("out"))
        .compile()
        .unwrap_or_else(|err| panic!("fixture must compile: {err}"))
}

/// Enum fields nested in struct parameters must stay within the variant range
/// declared by the compiled harness, and every generated call must execute.
#[test]
fn enum_handler_inputs_are_valid_variants_and_execute() {
    // 1. Compile the fixture and build the corpus from its solc output.
    let solc_output = solc_output();
    let harness = TestHarness::try_from(&solc_output).unwrap();
    let corpus = Corpus::new().with_solc_output(&solc_output);
    let handler = &harness.handlers()[0];
    assert_eq!(handler.name, "action");

    // 2. Generate calls and inspect the nested enum field.
    let mut rng = Rng::with_seed(42);
    let mut calls = Vec::new();
    let mut seen = [false; VARIANTS];
    for _ in 0..200 {
        let call = Call::random(&mut rng, handler, corpus.literals()).unwrap();
        let args = handler
            .abi_decode_input(&call.calldata()[4..])
            .unwrap_or_else(|err| panic!("generated calldata must decode: {err}"));
        let DynSolValue::Tuple(input) = &args[0] else {
            panic!("random must be a tuple");
        };
        let DynSolValue::Tuple(entity) = &input[0] else {
            panic!("entity must be a tuple");
        };
        let DynSolValue::Uint(mode_enum, 8) = entity[2] else {
            panic!("modeEnum must be a uint8");
        };
        let index = usize::try_from(mode_enum).unwrap();
        assert!(index < VARIANTS, "enum value {index} is out of range");
        seen[index] = true;
        calls.push(call);
    }
    assert_eq!(seen, [true, true], "both enum variants should be reachable");

    // 3. Execute every generated call on the deployed harness.
    let mut chain = Chain::empty(ChainConfig::default());
    let deployment = chain.deploy(&harness).unwrap();
    assert!(deployment.result.success);
    let target = deployment.address.unwrap();
    let deployer = chain.deployer();
    let transactions: Vec<Transaction> = calls
        .iter()
        .map(|call| call.transaction(target, deployer))
        .collect();
    let exec = chain.exec(&transactions).unwrap();
    let failures = exec.results.iter().filter(|result| !result.success).count();
    assert_eq!(
        failures, 0,
        "every generated call must reach the handler body"
    );
}
