// SPDX-License-Identifier: MIT
pragma solidity 0.8.36;

error BrokenInvariantError(string id, string description);

contract HandlerOnlyHarness {
    uint256 internal total;

    function increment(uint256 amount) external {
        total += amount % 10;
        if (total >= 10) {
            revert BrokenInvariantError({
                id: "HAN-001",
                description: "total reached 10"
            });
        }
    }
}
