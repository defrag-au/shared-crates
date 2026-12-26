// SPDX-License-Identifier: MIT
pragma solidity 0.8.24;

import {Test} from "forge-std/Test.sol";

import {EntityBase} from "../src/EntityBase.sol";
import {MeatTrays} from "../src/MeatTrays.sol";

/// The entity's limits on the tray contract, one test each: the roles are
/// narrow, a cap bounds a period, a voucher is good once and only here, the
/// guardian can only pause, and the owner holds the rest.
contract MeatTraysTest is Test {
    MeatTrays trays;

    address owner = makeAddr("owner");
    address steward = makeAddr("steward");
    address guardian = makeAddr("guardian");
    address winner = makeAddr("winner");
    address stranger = makeAddr("stranger");
    address signer;
    uint256 signerKey;

    uint64 constant DAY = 86_400;
    // 2026-12-22T00:00:00Z.
    uint256 constant MIDNIGHT = 1_798_502_400;

    function setUp() public {
        (signer, signerKey) = makeAddrAndKey("voucher-signer");
        vm.warp(MIDNIGHT + 10 hours);
        trays = deploy();
    }

    function deploy() internal returns (MeatTrays t) {
        t = new MeatTrays(
            owner,
            "Aussie Meat Trays",
            "TRAY",
            "https://example.invalid/trays/",
            "https://example.invalid/trays.json",
            owner,
            500,
            DAY,
            1
        );
        vm.startPrank(owner);
        t.setRole(t.VOUCHER_SIGNER(), signer, true);
        t.setRole(t.STEWARD(), steward, true);
        t.setRole(t.GUARDIAN(), guardian, true);
        vm.stopPrank();
    }

    function sign(MeatTrays t, uint256 key, address to, uint256 seed, uint256 deadline)
        internal
        view
        returns (bytes memory)
    {
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(key, t.trayDigest(to, seed, deadline));
        return abi.encodePacked(r, s, v);
    }

    /// Who `signature` recovers to when `t` reads it as a voucher for these
    /// values: the address the contract will name as unknown.
    function recovers(MeatTrays t, bytes memory signature, address to, uint256 seed, uint256 deadline)
        internal
        view
        returns (address)
    {
        (bytes32 r, bytes32 s) = abi.decode(abi.encodePacked(signature), (bytes32, bytes32));
        uint8 v = uint8(signature[64]);
        return ecrecover(t.trayDigest(to, seed, deadline), v, r, s);
    }

    function voucher(uint256 seed) internal view returns (uint256 deadline, bytes memory signature) {
        deadline = vm.getBlockTimestamp() + 1 hours;
        signature = sign(trays, signerKey, winner, seed, deadline);
    }

    // ---- minting -----------------------------------------------------------

    function test_a_signed_voucher_mints_its_tray_to_its_recipient() public {
        (uint256 deadline, bytes memory signature) = voucher(42);
        vm.prank(stranger); // whoever pays the gas
        uint256 id = trays.mint(winner, 42, deadline, signature);

        assertEq(id, 1);
        assertEq(trays.ownerOf(1), winner);
        assertEq(trays.seedOf(1), 42);
        assertEq(trays.totalSupply(), 1);
        assertTrue(trays.spent(bytes32(uint256(42))));
        assertEq(trays.tokenURI(1), "https://example.invalid/trays/1");
    }

    function test_the_digest_is_eip712_over_this_contract_on_this_chain() public view {
        bytes32 domain = keccak256(
            abi.encode(
                keccak256("EIP712Domain(string name,string version,uint256 chainId,address verifyingContract)"),
                keccak256("Aussie Meat Trays"),
                keccak256("1"),
                block.chainid,
                address(trays)
            )
        );
        bytes32 tray = keccak256(
            abi.encode(keccak256("Tray(address to,uint256 seed,uint256 deadline)"), winner, uint256(7), uint256(99))
        );
        assertEq(trays.domainSeparator(), domain);
        assertEq(trays.trayDigest(winner, 7, 99), keccak256(abi.encodePacked("\x19\x01", domain, tray)));
    }

    function test_a_voucher_from_a_key_without_the_role_is_refused() public {
        (, uint256 otherKey) = makeAddrAndKey("not-a-signer");
        uint256 deadline = vm.getBlockTimestamp() + 1 hours;
        bytes memory signature = sign(trays, otherKey, winner, 42, deadline);
        vm.expectRevert(abi.encodeWithSelector(EntityBase.VoucherSignerUnknown.selector, makeAddr("not-a-signer")));
        trays.mint(winner, 42, deadline, signature);
    }

    function test_a_voucher_is_refused_for_any_other_recipient_or_seed() public {
        (uint256 deadline, bytes memory signature) = voucher(42);
        address asStranger = recovers(trays, signature, stranger, 42, deadline);
        assertTrue(asStranger != signer);
        vm.expectRevert(abi.encodeWithSelector(EntityBase.VoucherSignerUnknown.selector, asStranger));
        trays.mint(stranger, 42, deadline, signature);

        address asOtherSeed = recovers(trays, signature, winner, 43, deadline);
        assertTrue(asOtherSeed != signer);
        vm.expectRevert(abi.encodeWithSelector(EntityBase.VoucherSignerUnknown.selector, asOtherSeed));
        trays.mint(winner, 43, deadline, signature);
    }

    function test_a_voucher_for_another_contract_is_refused() public {
        MeatTrays other = deploy();
        uint256 deadline = vm.getBlockTimestamp() + 1 hours;
        bytes memory forOther = sign(other, signerKey, winner, 42, deadline);
        address here = recovers(trays, forOther, winner, 42, deadline);
        assertTrue(here != signer);
        vm.expectRevert(abi.encodeWithSelector(EntityBase.VoucherSignerUnknown.selector, here));
        trays.mint(winner, 42, deadline, forOther);
    }

    function test_a_seed_mints_once_ever() public {
        (uint256 deadline, bytes memory signature) = voucher(42);
        trays.mint(winner, 42, deadline, signature);

        vm.warp(vm.getBlockTimestamp() + DAY);
        (deadline, signature) = voucher(42);
        vm.expectRevert(abi.encodeWithSelector(EntityBase.VoucherSpent.selector, bytes32(uint256(42))));
        trays.mint(winner, 42, deadline, signature);
    }

    function test_an_expired_voucher_is_refused() public {
        (uint256 deadline, bytes memory signature) = voucher(42);
        vm.warp(deadline + 1);
        vm.expectRevert(abi.encodeWithSelector(EntityBase.VoucherExpired.selector, deadline));
        trays.mint(winner, 42, deadline, signature);
    }

    // ---- the cap -----------------------------------------------------------

    function test_one_tray_a_utc_day() public {
        (uint256 deadline, bytes memory signature) = voucher(1);
        trays.mint(winner, 1, deadline, signature);
        assertEq(trays.remaining(trays.MINT()), 0);

        (deadline, signature) = voucher(2);
        uint256 today = vm.getBlockTimestamp() / DAY;
        vm.expectRevert(abi.encodeWithSelector(EntityBase.CapReached.selector, trays.MINT(), today, 2, 1));
        trays.mint(winner, 2, deadline, signature);

        // Midnight UTC opens the next window.
        vm.warp(MIDNIGHT + DAY);
        (deadline, signature) = voucher(2);
        trays.mint(winner, 2, deadline, signature);
        assertEq(trays.totalSupply(), 2);
    }

    function test_a_cap_set_to_nothing_refuses_everything() public {
        bytes32 mintCap = trays.MINT();
        vm.prank(owner);
        trays.setCap(mintCap, DAY, 0);
        (uint256 deadline, bytes memory signature) = voucher(1);
        uint256 today = vm.getBlockTimestamp() / DAY;
        vm.expectRevert(abi.encodeWithSelector(EntityBase.CapReached.selector, trays.MINT(), today, 1, 0));
        trays.mint(winner, 1, deadline, signature);
    }

    function test_a_cap_never_set_refuses_everything() public {
        bytes32 mintCap = trays.MINT();
        vm.prank(owner);
        trays.setCap(mintCap, 0, 0);
        (uint256 deadline, bytes memory signature) = voucher(1);
        vm.expectRevert(abi.encodeWithSelector(EntityBase.CapNotSet.selector, trays.MINT()));
        trays.mint(winner, 1, deadline, signature);
    }

    // ---- pause -------------------------------------------------------------

    function test_the_guardian_pauses_and_only_the_owner_unpauses() public {
        vm.prank(guardian);
        trays.pause();

        (uint256 deadline, bytes memory signature) = voucher(1);
        vm.expectRevert("Pausable: paused");
        trays.mint(winner, 1, deadline, signature);

        vm.prank(guardian);
        vm.expectRevert("Ownable: caller is not the owner");
        trays.unpause();

        vm.prank(owner);
        trays.unpause();
        trays.mint(winner, 1, deadline, signature);
    }

    function test_nobody_else_can_pause() public {
        vm.prank(stranger);
        vm.expectRevert(abi.encodeWithSelector(EntityBase.NotOwnerOrGuardian.selector, stranger));
        trays.pause();
    }

    function test_the_guardian_can_do_nothing_but_pause() public {
        bytes32 signerRole = trays.VOUCHER_SIGNER();
        bytes32 mintCap = trays.MINT();
        vm.startPrank(guardian);
        vm.expectRevert("Ownable: caller is not the owner");
        trays.setRole(signerRole, guardian, true);
        vm.expectRevert("Ownable: caller is not the owner");
        trays.setCap(mintCap, DAY, 100);
        vm.expectRevert(abi.encodeWithSelector(EntityBase.MissingRole.selector, trays.STEWARD(), guardian));
        trays.refresh(1, 1);
        vm.stopPrank();
    }

    function test_a_pause_does_not_stop_holders_trading() public {
        (uint256 deadline, bytes memory signature) = voucher(1);
        trays.mint(winner, 1, deadline, signature);
        vm.prank(owner);
        trays.setTransferValidator(address(0)); // no validator off a fork
        vm.prank(guardian);
        trays.pause();

        vm.prank(winner);
        trays.transferFrom(winner, stranger, 1);
        assertEq(trays.ownerOf(1), stranger);
    }

    // ---- rotation ----------------------------------------------------------

    function test_a_rotated_out_signer_is_worthless_and_its_successor_works() public {
        (address next, uint256 nextKey) = makeAddrAndKey("next-signer");
        bytes32 signerRole = trays.VOUCHER_SIGNER();
        vm.startPrank(owner);
        trays.setRole(signerRole, signer, false);
        trays.setRole(signerRole, next, true);
        vm.stopPrank();

        (uint256 deadline, bytes memory old) = voucher(1);
        vm.expectRevert(abi.encodeWithSelector(EntityBase.VoucherSignerUnknown.selector, signer));
        trays.mint(winner, 1, deadline, old);

        trays.mint(winner, 1, deadline, sign(trays, nextKey, winner, 1, deadline));
        assertEq(trays.ownerOf(1), winner);
    }

    // ---- the steward -------------------------------------------------------

    function test_the_steward_asks_for_a_metadata_refresh() public {
        (uint256 deadline, bytes memory signature) = voucher(1);
        trays.mint(winner, 1, deadline, signature);

        vm.expectEmit(address(trays));
        emit MeatTrays.MetadataUpdate(1);
        vm.prank(steward);
        trays.refresh(1, 1);
    }

    function test_the_steward_cannot_refresh_trays_that_do_not_exist() public {
        vm.prank(steward);
        vm.expectRevert(abi.encodeWithSelector(MeatTrays.NoSuchTokens.selector, 1, 1));
        trays.refresh(1, 1);
    }

    function test_a_pause_stops_the_steward() public {
        (uint256 deadline, bytes memory signature) = voucher(1);
        trays.mint(winner, 1, deadline, signature);
        vm.prank(guardian);
        trays.pause();
        vm.prank(steward);
        vm.expectRevert("Pausable: paused");
        trays.refresh(1, 1);
    }

    function test_only_the_steward_refreshes() public {
        bytes32 stewardRole = trays.STEWARD();
        vm.prank(stranger);
        vm.expectRevert(abi.encodeWithSelector(EntityBase.MissingRole.selector, stewardRole, stranger));
        trays.refresh(1, 1);
    }

    // ---- the owner ---------------------------------------------------------

    function test_everything_else_is_the_owners() public {
        bytes32 signerRole = trays.VOUCHER_SIGNER();
        bytes32 mintCap = trays.MINT();
        vm.startPrank(stranger);
        vm.expectRevert("Ownable: caller is not the owner");
        trays.setRole(signerRole, stranger, true);
        vm.expectRevert("Ownable: caller is not the owner");
        trays.setCap(mintCap, DAY, 100);
        vm.expectRevert("Ownable: caller is not the owner");
        trays.setBaseURI("x");
        vm.expectRevert("Ownable: caller is not the owner");
        trays.setContractURI("x");
        vm.expectRevert("Ownable: caller is not the owner");
        trays.setDefaultRoyalty(stranger, 1000);
        vm.expectRevert("Ownable: caller is not the owner");
        trays.setTransferValidator(address(0));
        vm.stopPrank();
    }

    function test_ownership_moves_in_two_steps_and_takes_the_validator_with_it() public {
        address next = makeAddr("next-owner");
        vm.prank(owner);
        trays.transferOwnership(next);
        assertEq(trays.owner(), owner);

        vm.prank(next);
        trays.acceptOwnership();
        assertEq(trays.owner(), next);

        vm.prank(owner);
        vm.expectRevert("Ownable: caller is not the owner");
        trays.setTransferValidator(address(0));
        vm.prank(next);
        trays.setTransferValidator(address(0));
    }

    function test_it_cannot_be_deployed_without_an_owner() public {
        vm.expectRevert(abi.encodeWithSelector(EntityBase.MissingRole.selector, bytes32(0), address(0)));
        new MeatTrays(address(0), "Aussie Meat Trays", "TRAY", "", "", owner, 500, DAY, 1);
    }

    // ---- what it says it is -------------------------------------------------

    function test_it_is_erc721_erc721c_erc2981_and_erc4906() public view {
        assertTrue(trays.supportsInterface(0x80ac58cd)); // ERC-721
        assertTrue(trays.supportsInterface(0x2a55205a)); // ERC-2981
        assertTrue(trays.supportsInterface(0x49064906)); // ERC-4906
        assertEq(trays.getTransferValidator(), trays.DEFAULT_TRANSFER_VALIDATOR());
        (address receiver, uint256 royalty) = trays.royaltyInfo(1, 10_000);
        assertEq(receiver, owner);
        assertEq(royalty, 500);
    }
}
