/** The chain a signature is bound to. A signature for one chain is worthless on another. */
export interface Network {
  readonly chainId: string;
  readonly networkId: string;
  /** 64 hex digits. When set, a node reporting another genesis is refused. */
  readonly genesisHash?: string;
}

/** The public testnet, as pinned in `packaging/windows/chain-888.conf`. */
export const TESTNET_888: Network = Object.freeze({
  chainId: '888',
  networkId: 'testnet',
  genesisHash: '553a3758386d9631037d7469686acb4a121ced81dcf5cde256e2d05667c5f332', // pragma: allowlist secret -- public genesis hash
});
