# entity-contracts

The Solidity side of the **project entity**: a signer with its own hot keys
whose blast radius the contracts bound. A Foundry project, not a crate (the
workspace's `Cargo.toml` excludes it).

- `src/EntityBase.sol`: what any contract the entity acts on carries.
  - **Roles**, each held by an address the owner can take away again (rotation):
    `VOUCHER_SIGNER` signs vouchers, `STEWARD` makes the calls a contract
    names for it, `GUARDIAN` can pause and nothing else.
  - **Owner**: OpenZeppelin `Ownable2Step`, meant to be a Safe. Sets roles and
    caps; the only one who can unpause.
  - **Caps per period**: `limit` per window of `period` seconds, windows
    counted from the Unix epoch (86400 is a UTC day). A cap never set refuses
    everything.
  - **Vouchers**: EIP-712 under this contract and chain, an expiry, and a
    spent set keyed by what the voucher is for.
- `src/MeatTrays.sol`: Aussie Meat Trays, the rehearsal collection. ERC721-C
  (Limit Break's creator-token-standards, as PERPs), ERC-2981 royalties,
  ERC-4906 refreshes. A tray is its seed: each seed mints once, on a voucher,
  at most once a UTC day. The steward can only ask for a metadata refresh. A
  pause stops minting and the steward, never holders trading.

Design: unify-space `docs/project-entity.md`. The rehearsal, and why trays:
hodlcroft/compositor `docs/meat-tray-butcher-rehearsal.md`.

## Commands

Foundry comes from the defrag-nix devshell (`evm-solidity`, in
`rust-worker-stack`). Until this repository's `flake.lock` takes the defrag-nix
revision that adds it, run through a defrag-nix checkout:
`direnv exec ~/code/defrag/defrag-nix forge …`.

```sh
forge soldeer install                          # dependencies, from soldeer.lock
forge build
forge test --no-match-path "test/fork/*"       # unit tests, no network
forge test --match-path "test/fork/*"          # Robinhood Chain mainnet fork
forge fmt src test
forge lint src
```

The fork tests read live Robinhood Chain (`[rpc_endpoints] robinhood`) and send
nothing. They deploy a tray contract on the fork, confirm it uses the live
transfer validator, confirm the raffle partner's RaffleManager cannot take a
prize until whitelisted (`CreatorTokenTransferValidator__CallerOrFromMustBeWhitelisted`),
then walk the whitelisting flow from compositor
`docs/raffle-validator-whitelist.md` and see the RaffleManager move the prize.

## Dependencies

- `creator-token-standards` v5.0.0 (git, with its submodules: soldeer's
  `recursive_deps`). It pins **OpenZeppelin 4.8.3**, so the contracts are
  written against 4.8: `security/Pausable`, revert strings for `Ownable`, no
  `AccessControlDefaultAdminRules` (hence the roles in `EntityBase`).
- `forge-std` 1.18.0, tests only (the copy creator-token-standards pins is too
  old for view asserts).

## Not built yet

- **The delay queue** for large actions: no tray action is large. It belongs
  with the treasurer, whose limits are the Safe's allowance first.
- **Claim roots** (one Merkle root a period, winners claim with a proof): the
  losing-ticket token is optional in the rehearsal.
- **A deploy script** and the owner calls that follow it (roles, the
  whitelisting flow) as prepared calls for the owner's `/sign` page.
