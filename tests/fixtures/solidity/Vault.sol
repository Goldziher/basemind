// SPDX-License-Identifier: MIT
pragma solidity ^0.8.20;

import {IToken as Token, Ownable} from "./IToken.sol";
import "./Math.sol";
import * as Util from "../lib/Util.sol";

library Safe {
    function add(uint256 a, uint256 b) internal pure returns (uint256) {
        return a + b;
    }
}

abstract contract Owned {
    address internal owner;

    event OwnerChanged(address indexed previous);

    modifier onlyOwner() {
        require(msg.sender == owner);
        _;
    }

    function setOwner(address next) public virtual onlyOwner {
        emit OwnerChanged(owner);
        owner = next;
    }
}

contract Vault is Owned {
    using Safe for uint256;

    uint256 public total;

    function deposit(uint256 amount) public {
        total = total.add(amount);
    }

    function deposit(uint256 amount, address who) public {
        total = Safe.add(total, amount);
    }

    function topUp(uint256 amount) public {
        deposit(amount);
    }

    function setOwner(address next) public override onlyOwner {
        super.setOwner(next);
    }
}

uint256 constant LIMIT = 10;

error Denied(address who);

function helper() pure returns (uint256) {
    return LIMIT;
}
