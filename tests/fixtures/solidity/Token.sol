// SPDX-License-Identifier: MIT
pragma solidity ^0.8.20;

import "./IToken.sol";
import {Math as M} from '../lib/Math.sol';
import * as Base from "@oz/access/Ownable.sol";

library Safe {
    function add(uint256 a, uint256 b) internal pure returns (uint256) {
        return a + b;
    }
}

contract Token is IToken {
    event Moved(address indexed to, uint256 amount);

    function move(address to, uint256 amount) external {
        emit Moved(to, Safe.add(amount, 0));
    }
}

function helper() pure returns (uint256) {
    return 1;
}
