/** The node installer, straight from the repository. */
export const INSTALL_SCRIPT_URL =
  'https://raw.githubusercontent.com/BBLB-Byte/relay-panel/main/scripts/relay-node-install.sh';

/**
 * No third-party mirror is allowed to supply the root-run installer script:
 * unlike the binary it cannot be checked against a release hash.
 */
export const INSTALL_TRUSTED_PREFIXES = [] as const;

/**
 * One pasteable bash line: fetch the installer directly, then run it with the
 * token and panel address.
 *
 * It goes through a temp file, not `bash <(curl ...)`, so a download that dies
 * half way (curl exits non-zero) is thrown away and bash never runs a truncated
 * script.
 */
export function buildInstallCommand(token: string, panelUrl: string): string {
  return (
    `f=$(mktemp); curl -fsSL --connect-timeout 5 --max-time 20 --max-filesize 2097152 -o "$f" ` +
    `"${INSTALL_SCRIPT_URL}" && bash "$f" -t ${token} -u ${panelUrl}; rm -f "$f"`
  );
}
