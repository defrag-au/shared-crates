// SPDX-License-Identifier: MIT
pragma solidity 0.8.24;

import {Ownable2Step} from "@openzeppelin/contracts/access/Ownable2Step.sol";
import {Pausable} from "@openzeppelin/contracts/security/Pausable.sol";
import {EIP712} from "@openzeppelin/contracts/utils/cryptography/EIP712.sol";
import {ECDSA} from "@openzeppelin/contracts/utils/cryptography/ECDSA.sol";

/// @title EntityBase
/// @notice What a contract the project entity acts on carries, whatever it is a
///         contract of: narrow roles held by the entity's hot keys, an owner who
///         holds everything else, caps per period, single-use EIP-712 vouchers,
///         and a pause.
///
///         The design assumes a hot key leaks one day. A key here owns nothing:
///         its power is only what a role lets its address do, the owner can
///         take the role away (rotation), a cap bounds what it can do in one
///         period, and the guardian can stop it.
///
///         - The **owner** (a Safe) sets roles and caps, and is the only one
///           who can unpause. Two-step transfer, so a typo cannot lose it.
///         - A **voucher signer** signs vouchers; it sends nothing itself.
///         - A **steward** makes the narrow calls a contract names for it.
///         - A **guardian** can pause, and nothing else.
///
///         A cap that was never set refuses everything (fail closed).
///
///         Design: unify-space `docs/project-entity.md`.
abstract contract EntityBase is Ownable2Step, Pausable, EIP712 {
    /// @notice Signs vouchers a contract redeems.
    bytes32 public constant VOUCHER_SIGNER = keccak256("VOUCHER_SIGNER");
    /// @notice Makes the calls a contract names for it.
    bytes32 public constant STEWARD = keccak256("STEWARD");
    /// @notice Pauses.
    bytes32 public constant GUARDIAN = keccak256("GUARDIAN");

    /// @notice How much of something may happen in one period: `limit` in each
    ///         window of `period` seconds, windows counted from the Unix epoch
    ///         (a period of 86400 is a UTC day).
    struct Cap {
        uint64 period;
        uint64 limit;
    }

    error MissingRole(bytes32 role, address account);
    error NotOwnerOrGuardian(address account);
    error CapNotSet(bytes32 cap);
    error CapReached(bytes32 cap, uint256 window, uint256 used, uint256 limit);
    error VoucherExpired(uint256 deadline);
    error VoucherSpent(bytes32 key);
    error VoucherSignerUnknown(address recovered);

    event RoleSet(bytes32 indexed role, address indexed account, bool held);
    event CapSet(bytes32 indexed cap, uint64 period, uint64 limit);
    event VoucherRedeemed(bytes32 indexed key, address indexed signer);

    mapping(bytes32 role => mapping(address account => bool)) private _roles;
    mapping(bytes32 cap => Cap) private _caps;
    mapping(bytes32 cap => mapping(uint256 window => uint256)) private _used;
    mapping(bytes32 key => bool) private _spent;

    constructor(address owner_, string memory domainName, string memory domainVersion)
        EIP712(domainName, domainVersion)
    {
        if (owner_ == address(0)) revert MissingRole(bytes32(0), owner_);
        _transferOwnership(owner_);
    }

    modifier onlyRole(bytes32 role) {
        if (!_roles[role][msg.sender]) revert MissingRole(role, msg.sender);
        _;
    }

    // ---- roles -------------------------------------------------------------

    function hasRole(bytes32 role, address account) public view returns (bool) {
        return _roles[role][account];
    }

    /// @notice Give `account` the role, or take it away. Rotating a key is one
    ///         call of each.
    function setRole(bytes32 role, address account, bool held) external onlyOwner {
        _roles[role][account] = held;
        emit RoleSet(role, account, held);
    }

    // ---- pause -------------------------------------------------------------

    /// @notice Stop everything the entity does here. The guardian or the owner.
    function pause() external {
        if (msg.sender != owner() && !_roles[GUARDIAN][msg.sender]) {
            revert NotOwnerOrGuardian(msg.sender);
        }
        _pause();
    }

    /// @notice Only the owner starts it again: a guardian that pauses by
    ///         mistake costs time, never control.
    function unpause() external onlyOwner {
        _unpause();
    }

    // ---- caps --------------------------------------------------------------

    function setCap(bytes32 cap, uint64 period, uint64 limit) external onlyOwner {
        _setCap(cap, period, limit);
    }

    function capOf(bytes32 cap) external view returns (Cap memory) {
        return _caps[cap];
    }

    /// @notice What is left of `cap` in the current window.
    function remaining(bytes32 cap) external view returns (uint256) {
        Cap memory c = _caps[cap];
        if (c.period == 0) return 0;
        uint256 used = _used[cap][block.timestamp / c.period];
        return used >= c.limit ? 0 : c.limit - used;
    }

    function _setCap(bytes32 cap, uint64 period, uint64 limit) internal {
        _caps[cap] = Cap(period, limit);
        emit CapSet(cap, period, limit);
    }

    /// @dev Count `amount` against `cap` in the current window, or revert.
    function _spend(bytes32 cap, uint256 amount) internal {
        Cap memory c = _caps[cap];
        if (c.period == 0) revert CapNotSet(cap);
        uint256 window = block.timestamp / c.period;
        uint256 used = _used[cap][window] + amount;
        if (used > c.limit) revert CapReached(cap, window, used, c.limit);
        _used[cap][window] = used;
    }

    // ---- vouchers ----------------------------------------------------------

    function spent(bytes32 key) external view returns (bool) {
        return _spent[key];
    }

    /// @notice The EIP-712 domain separator vouchers are signed under: this
    ///         contract, on this chain.
    function domainSeparator() external view returns (bytes32) {
        return _domainSeparatorV4();
    }

    /// @dev Redeem the voucher whose typed struct hashes to `structHash`, once
    ///      per `key`: it must be unexpired and signed by a voucher signer.
    function _redeem(bytes32 structHash, bytes32 key, uint256 deadline, bytes calldata signature) internal {
        // A deadline is hours or days away; a block's timestamp drifting by
        // seconds does not matter to it.
        // forge-lint: disable-next-line(block-timestamp)
        if (block.timestamp > deadline) revert VoucherExpired(deadline);
        if (_spent[key]) revert VoucherSpent(key);
        address signer = ECDSA.recover(_hashTypedDataV4(structHash), signature);
        if (!_roles[VOUCHER_SIGNER][signer]) revert VoucherSignerUnknown(signer);
        _spent[key] = true;
        // The only call above is to the ecrecover precompile, which cannot
        // re-enter.
        // forge-lint: disable-next-line(reentrancy-events)
        emit VoucherRedeemed(key, signer);
    }
}
