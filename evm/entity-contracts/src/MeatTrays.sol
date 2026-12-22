// SPDX-License-Identifier: MIT
pragma solidity 0.8.24;

import {ERC721C} from "@limitbreak/creator-token-standards/erc721c/ERC721C.sol";
import {ERC721OpenZeppelin} from "@limitbreak/creator-token-standards/token/erc721/ERC721OpenZeppelin.sol";
import {BasicRoyalties} from "@limitbreak/creator-token-standards/programmable-royalties/BasicRoyalties.sol";
import {ERC2981} from "@openzeppelin/contracts/token/common/ERC2981.sol";

import {EntityBase} from "./EntityBase.sol";

/// @title MeatTrays
/// @notice Aussie Meat Trays: one tray a day, minted against a voucher the
///         Butcher (the project entity) signs, then raffled.
///
///         ERC721-C, as PERPs is, so a transfer goes through the collection's
///         transfer validator and the raffle's operator has to be whitelisted
///         on it (compositor `docs/raffle-validator-whitelist.md`).
///
///         - A tray is its seed. A voucher names the seed, who receives the
///           tray and a deadline; each seed mints once, ever.
///         - Anyone may submit a voucher (whoever pays the gas); only a voucher
///           signer's signature makes it good.
///         - At most `MINT` per period: one a UTC day, set at deployment.
///         - The steward can only ask marketplaces to read the metadata again.
///         - A pause stops minting and the steward. It never stops holders
///           trading: that is the validator's business, not the entity's.
///
///         Rehearsal plan: compositor `docs/meat-tray-butcher-rehearsal.md`.
contract MeatTrays is EntityBase, ERC721C, BasicRoyalties {
    /// @notice The cap mints are counted against.
    bytes32 public constant MINT = keccak256("MINT");

    /// @notice What a voucher signer signs for one tray.
    bytes32 public constant TRAY_TYPEHASH = keccak256("Tray(address to,uint256 seed,uint256 deadline)");

    /// @dev ERC-4906.
    bytes4 private constant ERC4906_INTERFACE_ID = 0x49064906;

    /// @dev ERC-4906: marketplaces read the metadata of these tokens again.
    event MetadataUpdate(uint256 tokenId);
    event BatchMetadataUpdate(uint256 fromTokenId, uint256 toTokenId);
    /// @notice A tray was minted from its seed.
    event TrayMinted(uint256 indexed tokenId, uint256 indexed seed, address indexed to);
    event ContractURISet(string uri);

    error NoSuchTokens(uint256 fromTokenId, uint256 toTokenId);

    /// @notice How many trays have been minted. Token ids run from 1.
    uint256 public totalSupply;
    /// @notice The seed each tray was minted from.
    mapping(uint256 tokenId => uint256) public seedOf;

    string private _base;
    string private _contractUri;

    /// @param owner_ The owner: the project's Safe.
    /// @param royaltyReceiver Where ERC-2981 royalties go.
    /// @param royaltyBps The royalty, in basis points.
    /// @param mintPeriod The mint cap's window, in seconds (86400 for a day).
    /// @param mintLimit Trays a window (1).
    constructor(
        address owner_,
        string memory name_,
        string memory symbol_,
        string memory baseUri,
        string memory contractUri,
        address royaltyReceiver,
        uint96 royaltyBps,
        uint64 mintPeriod,
        uint64 mintLimit
    ) EntityBase(owner_, name_, "1") ERC721OpenZeppelin(name_, symbol_) BasicRoyalties(royaltyReceiver, royaltyBps) {
        _base = baseUri;
        _contractUri = contractUri;
        _setCap(MINT, mintPeriod, mintLimit);
    }

    // ---- minting -----------------------------------------------------------

    /// @notice Mint the tray `seed` to `to`, on a voucher a voucher signer
    ///         signed for exactly these values.
    function mint(address to, uint256 seed, uint256 deadline, bytes calldata signature)
        external
        whenNotPaused
        returns (uint256 tokenId)
    {
        _spend(MINT, 1);
        _redeem(keccak256(abi.encode(TRAY_TYPEHASH, to, seed, deadline)), bytes32(seed), deadline, signature);
        tokenId = ++totalSupply;
        seedOf[tokenId] = seed;
        // The only call before this is `_redeem`'s ecrecover precompile, which
        // cannot re-enter.
        // forge-lint: disable-next-line(reentrancy-events)
        emit TrayMinted(tokenId, seed, to);
        // Last: a contract recipient is called back, and by then the cap is
        // spent, the voucher is spent and the tray is recorded.
        _safeMint(to, tokenId);
    }

    /// @notice The digest a voucher signer signs for a tray: for checking a
    ///         signer's encoding against the contract's.
    function trayDigest(address to, uint256 seed, uint256 deadline) external view returns (bytes32) {
        return _hashTypedDataV4(keccak256(abi.encode(TRAY_TYPEHASH, to, seed, deadline)));
    }

    // ---- the steward -------------------------------------------------------

    /// @notice Ask marketplaces to read trays `fromTokenId`..`toTokenId` again.
    function refresh(uint256 fromTokenId, uint256 toTokenId) external onlyRole(STEWARD) whenNotPaused {
        if (fromTokenId == 0 || fromTokenId > toTokenId || toTokenId > totalSupply) {
            revert NoSuchTokens(fromTokenId, toTokenId);
        }
        if (fromTokenId == toTokenId) {
            emit MetadataUpdate(fromTokenId);
        } else {
            emit BatchMetadataUpdate(fromTokenId, toTokenId);
        }
    }

    // ---- the owner ---------------------------------------------------------

    function setBaseURI(string calldata baseUri) external onlyOwner {
        _base = baseUri;
        if (totalSupply > 0) emit BatchMetadataUpdate(1, totalSupply);
    }

    function setContractURI(string calldata contractUri) external onlyOwner {
        _contractUri = contractUri;
        emit ContractURISet(contractUri);
    }

    function setDefaultRoyalty(address receiver, uint96 feeNumerator) external onlyOwner {
        _setDefaultRoyalty(receiver, feeNumerator);
    }

    // ---- reads -------------------------------------------------------------

    /// @notice The collection's metadata, for marketplaces.
    function contractURI() external view returns (string memory) {
        return _contractUri;
    }

    function _baseURI() internal view override returns (string memory) {
        return _base;
    }

    function supportsInterface(bytes4 interfaceId) public view override(ERC721C, ERC2981) returns (bool) {
        return interfaceId == ERC4906_INTERFACE_ID || ERC721C.supportsInterface(interfaceId)
            || ERC2981.supportsInterface(interfaceId);
    }

    /// @dev Creator-token settings (the validator) are the owner's.
    function _requireCallerIsContractOwner() internal view override {
        _checkOwner();
    }
}
