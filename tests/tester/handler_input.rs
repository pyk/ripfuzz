//! Handlers taking Solidity enums or fixed-size bytes must receive valid inputs
//! so calls reach the handler body instead of reverting in the ABI decoder.

use alloy_dyn_abi::{DynSolValue, JsonAbiExt};
use fastrand::Rng;

use ripfuzz::compilers::solc::{Solc, SolcOutput};
use ripfuzz::evm::{Chain, ChainConfig, Transaction};
use ripfuzz::tester::{Call, Corpus, TestHarness};

const VERSION: &str = "0.8.36";
const DIR: &str = "fixtures/tester/handler-input";
const VARIANTS: usize = 2;
const FIXED_BYTES_SIZES: [usize; 6] = [1, 4, 28, 28, 31, 32];
const CALL_COUNT: usize = 200;

/// Compile the given fixture into a temporary out directory.
fn solc_output(name: &str) -> SolcOutput {
    let tmp = tempfile::tempdir().unwrap();
    Solc::new()
        .with_version(VERSION)
        .with_target(format!("{DIR}/{name}.sol"))
        .with_out(tmp.path().join("out"))
        .compile()
        .unwrap_or_else(|err| panic!("fixture {name} must compile: {err}"))
}

/// Assert that every generated `bytesN` word has zero bytes after `size`.
fn assert_zero_padding(value: &DynSolValue, sizes: &mut impl Iterator<Item = usize>) {
    match value {
        DynSolValue::FixedBytes(word, size) => {
            let expected_size = sizes.next().expect("fixed bytes field count must match");
            assert_eq!(*size, expected_size);
            let mut expected = vec![0u8; 32];
            expected[..*size].copy_from_slice(&word[..*size]);
            assert_eq!(
                word.as_slice(),
                expected.as_slice(),
                "bytes{size} word must have zero trailing padding"
            );
        }
        DynSolValue::Tuple(values)
        | DynSolValue::Array(values)
        | DynSolValue::FixedArray(values) => {
            for value in values {
                assert_zero_padding(value, sizes);
            }
        }
        _ => {}
    }
}

/// Enum fields nested in struct parameters must stay within the variant range
/// declared by the compiled harness, and every generated call must execute.
#[test]
fn enum_handler_inputs_are_valid_variants_and_execute() {
    // 1. Compile the fixture and build the corpus from its solc output.
    let solc_output = solc_output("HarnessWithEnumInput");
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

/// Nested `bytesN` fields in generated handler calls have zero padding and
/// pass Solidity's ABI decoder instead of reverting before the handler body.
#[test]
fn fixed_bytes_handler_inputs_have_zero_padding() {
    // 1. Compile the fixture and build the corpus from its solc output.
    let solc_output = solc_output("HarnessWithFixedBytesInput");
    let harness = TestHarness::try_from(&solc_output).unwrap();
    let corpus = Corpus::new().with_solc_output(&solc_output);
    let handler = &harness.handlers()[0];
    assert_eq!(handler.name, "action");

    // 2. Generate calls and check every fixed-bytes word in their arguments.
    let mut rng = Rng::with_seed(42);
    let mut calls = Vec::new();
    for _ in 0..CALL_COUNT {
        let call = Call::random(&mut rng, handler, corpus.literals()).unwrap();
        let args = handler
            .abi_decode_input(&call.calldata()[4..])
            .unwrap_or_else(|err| panic!("generated calldata must decode: {err}"));
        assert_zero_padding(
            &DynSolValue::Tuple(args),
            &mut FIXED_BYTES_SIZES.iter().copied(),
        );
        calls.push(call);
    }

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
