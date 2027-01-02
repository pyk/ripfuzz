// SPDX-License-Identifier: MIT
pragma solidity 0.8.36;

contract HarnessWithFixedBytesInput {
    struct WithdrawalRequestAmountRandomInput {
        bytes28 ownerAccountId;
        bytes28 assetId;
        bytes31 thirtyOne;
        bytes32 full;
    }

    struct WithdrawalActionRandomInput {
        address actor;
        bytes1 one;
        bytes4 four;
        WithdrawalRequestAmountRandomInput amount;
    }

    bytes28 private constant OWNER_ACCOUNT_ID =
        0x1234567890abcdef1234567890abcdef1234567890abcdef12345678;
    bytes4 private shortLiteral = 0xabcd1234;

    uint256 public calls;
    bytes28 public lastOwnerAccountId;

    function action(WithdrawalActionRandomInput memory random) external {
        calls += 1;
        lastOwnerAccountId = random.amount.ownerAccountId;
        if (random.amount.ownerAccountId == OWNER_ACCOUNT_ID) {
            calls += 1;
        }
        if (random.four == shortLiteral) {
            calls += 1;
        }
    }

    function invariant_Probe() external {}
}
