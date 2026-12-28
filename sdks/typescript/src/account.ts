import { ed25519 } from '@noble/curves/ed25519.js';
import { hmac } from '@noble/hashes/hmac.js';
import { sha512 } from '@noble/hashes/sha2.js';
import { sha3_256 } from '@noble/hashes/sha3.js';
import { bytesToHex, hexToBytes, utf8ToBytes } from '@noble/hashes/utils.js';
import { generateMnemonic, mnemonicToSeedSync, validateMnemonic } from '@scure/bip39';
import { wordlist } from '@scure/bip39/wordlists/english.js';

/** `0x` and the first 20 bytes of SHA3-256 of the ed25519 public key. */
export function addressFromPublicKey(publicKey: Uint8Array): string {
  if (publicKey.length !== 32) throw new TypeError('An ed25519 public key has 32 bytes');
  return `0x${bytesToHex(sha3_256(publicKey).slice(0, 20))}`;
}

/** A new 12-word recovery phrase from the system's secure random source. */
export function newRecoveryPhrase(): string {
  return generateMnemonic(wordlist, 128);
}

/** A key held in this process only. No method returns it and nothing here sends it anywhere. */
export class Account {
  readonly address: string;
  readonly publicKey: string;
  #secret: Uint8Array | null;

  private constructor(secret: Uint8Array) {
    const publicKey = ed25519.getPublicKey(secret);
    this.#secret = secret;
    this.publicKey = bytesToHex(publicKey);
    this.address = addressFromPublicKey(publicKey);
  }

  /** The same account the WRFCoin web and phone wallets open from this phrase. */
  static fromRecoveryPhrase(phrase: string, passphrase = ''): Account {
    const words = phrase.trim().toLowerCase().replace(/\s+/g, ' ');
    // Without the checksum test a mistyped word would silently open a different, empty account.
    if (!validateMnemonic(words, wordlist)) throw new TypeError('Not a valid recovery phrase');
    const seed = mnemonicToSeedSync(words, passphrase);
    const master = hmac(sha512, utf8ToBytes('ed25519 seed'), seed);
    const account = new Account(master.slice(0, 32));
    seed.fill(0);
    master.fill(0);
    return account;
  }

  /** From a 32-byte ed25519 seed as 64 hex digits. */
  static fromSecretHex(secretHex: string): Account {
    if (!/^[0-9a-fA-F]{64}$/.test(secretHex)) throw new TypeError('A secret key is 64 hex digits');
    return new Account(hexToBytes(secretHex));
  }

  sign(message: Uint8Array): string {
    if (!this.#secret) throw new Error('This account was destroyed');
    return bytesToHex(ed25519.sign(message, this.#secret));
  }

  /** Overwrite the key in memory. */
  destroy(): void {
    this.#secret?.fill(0);
    this.#secret = null;
  }
}
