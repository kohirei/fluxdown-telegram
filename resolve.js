// SPDX-License-Identifier: GPL-3.0-only
// Only tasks tagged by updateMedia use the relay. Never rewrite a remote URL.
globalThis.resolve = ({ url }) => {
  const match = /^(http:\/\/127\.0\.0\.1:([1-9]\d{0,4})\/media\/[a-f0-9]{48})#fluxdown-telegram=([1-9]\d{0,9})$/.exec(url);
  if (!match || Number(match[2]) > 65535) return null;
  const totalBytes = Number(match[3]);
  if (totalBytes > 4 * 1024 ** 3) return null;
  return {
    url: match[1],
    ephemeral: true,
    totalBytes,
    rangeSupported: true,
    // Each worker advances in windows the relay can serve entirely from disk.
    request: { maxRangeBytes: 1024 * 1024 },
  };
};
