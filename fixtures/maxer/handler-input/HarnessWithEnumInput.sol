// SPDX-License-Identifier: MIT
pragma solidity 0.8.36;

contract HarnessWithEnumInput {
    enum EntityMode { Existing, Absent }

    struct ExampleEntity {
        uint256 seed;
        uint8 mode;
        EntityMode modeEnum;
    }

    struct ProbeRandomInput {
        ExampleEntity entity;
        uint256 otherSeed;
    }

    uint256 public lastMode;

    function action(ProbeRandomInput memory random) external {
        lastMode = uint256(random.entity.modeEnum);
    }

    function value() external view returns (uint256) {
        return lastMode;
    }
}
