// SPDX-License-Identifier: MIT
pragma solidity 0.8.24;

import {Test} from "forge-std/Test.sol";

import {MeatTrays} from "../../src/MeatTrays.sol";

/// The typed-list transfer validator on Robinhood Chain, as compositor
/// `docs/raffle-validator-whitelist.md` read it (2026-12-13/20).
interface ITypedListValidator {
    function lastListId() external view returns (uint48);
    function listOwners(uint48 id) external view returns (address);
    function createListCopy(string calldata name, uint48 sourceListId) external returns (uint48);
    function addAccountsToList(uint48 id, uint8 listType, address[] calldata accounts) external;
    function applyListToCollection(address collection, uint48 id) external;
    function isAccountInList(uint48 id, uint8 listType, address account) external view returns (bool);
    function isAccountInListByCollection(address collection, uint8 listType, address account)
        external
        view
        returns (bool);
    function getListAccounts(uint48 id, uint8 listType) external view returns (address[] memory);
}

/// The tray contract on a fork of Robinhood Chain mainnet: the real
/// validator, the raffle partner's real RaffleManager. Nothing is sent.
///
/// Run: `forge test --match-path "test/fork/*"` (needs the RPC in
/// foundry.toml's `[rpc_endpoints]`).
contract RobinhoodForkTest is Test {
    ITypedListValidator constant VALIDATOR = ITypedListValidator(0x721C008fdff27BF06E7E123956E2Fe03B63342e3);
    address constant RAFFLE_MANAGER = 0x4f162E43cDdF34Ac46cD3D5eA35176c1612AdBd8;
    uint8 constant WHITELIST = 1;
    uint8 constant AUTHORIZERS = 2;

    MeatTrays trays;
    address owner = makeAddr("owner");
    address butcher = makeAddr("butcher-wallet");
    address winner = makeAddr("winner");
    address signer;
    uint256 signerKey;

    function setUp() public {
        vm.createSelectFork("robinhood");
        assertEq(block.chainid, 4663);
        (signer, signerKey) = makeAddrAndKey("voucher-signer");

        trays = new MeatTrays(owner, "Aussie Meat Trays", "TRAY", "", "", owner, 500, 86_400, 1);
        bytes32 signerRole = trays.VOUCHER_SIGNER();
        vm.prank(owner);
        trays.setRole(signerRole, signer, true);

        // Today's tray, to the Butcher's wallet: the prize.
        uint256 deadline = block.timestamp + 1 hours;
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(signerKey, trays.trayDigest(butcher, 1, deadline));
        trays.mint(butcher, 1, deadline, abi.encodePacked(r, s, v));

        // The Butcher lets the raffle take it.
        vm.prank(butcher);
        trays.setApprovalForAll(RAFFLE_MANAGER, true);
    }

    function test_the_trays_use_the_live_validator() public view {
        assertEq(trays.getTransferValidator(), address(VALIDATOR));
        assertGt(address(VALIDATOR).code.length, 0);
    }

    function test_the_raffle_cannot_take_a_prize_until_it_is_whitelisted() public {
        vm.prank(RAFFLE_MANAGER);
        vm.expectRevert(abi.encodeWithSignature("CreatorTokenTransferValidator__CallerOrFromMustBeWhitelisted()"));
        trays.transferFrom(butcher, winner, 1);
    }

    /// The doc's flow, on our own collection: copy list 0, whitelist the
    /// RaffleManager on the copy, apply the copy. Then the raffle can move
    /// the prize, and the copy still carries everything list 0 did.
    function test_the_whitelisting_flow_lets_the_raffle_take_the_prize() public {
        vm.startPrank(owner);
        uint48 list = VALIDATOR.createListCopy("Aussie Meat Trays + RaffleManager", 0);
        assertEq(VALIDATOR.listOwners(list), owner);

        address[] memory raffle = new address[](1);
        raffle[0] = RAFFLE_MANAGER;
        VALIDATOR.addAccountsToList(list, WHITELIST, raffle);
        assertTrue(VALIDATOR.isAccountInList(list, WHITELIST, RAFFLE_MANAGER));

        // Never apply a partial list: the copy must hold all of list 0.
        for (uint8 kind = WHITELIST; kind <= AUTHORIZERS; ++kind) {
            address[] memory carried = VALIDATOR.getListAccounts(0, kind);
            for (uint256 k = 0; k < carried.length; ++k) {
                assertTrue(VALIDATOR.isAccountInList(list, kind, carried[k]));
            }
        }

        VALIDATOR.applyListToCollection(address(trays), list);
        vm.stopPrank();
        assertTrue(VALIDATOR.isAccountInListByCollection(address(trays), WHITELIST, RAFFLE_MANAGER));

        vm.prank(RAFFLE_MANAGER);
        trays.transferFrom(butcher, winner, 1);
        assertEq(trays.ownerOf(1), winner);
    }
}
