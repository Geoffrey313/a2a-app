/**
 * Build the shell command that opens a workspace by starting the daemon with
 * the configuration and state directory aligned.
 *
 * Paths are wrapped in single quotes with embedded single quotes escaped, so a
 * folder name containing a space, a quote or any shell metacharacter is passed
 * literally to the daemon. The command never interpolates a path unquoted.
 */
export function posixQuote(value: string): string {
  return `'${value.replace(/'/g, "'\\''")}'`;
}

export function buildOpenCommand(configPath: string, dataDir: string): string {
  return `A2A_CONFIG=${posixQuote(configPath)} A2AD_DATA_DIR=${posixQuote(dataDir)} a2ad`;
}
