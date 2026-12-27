// All messages are constants. Never propagate external exceptions, argv or process output.
const messages = Object.freeze({
  CONFIG_INVALID: 'Use the closed bridge schema. Unknown keys, unsafe settings and invalid values are rejected.',
  CONFIG_BUSY: 'Another config edit is in progress. Retry when it finishes.',
  INVALID_ARGUMENT: 'Invalid command or argument. See help for the accepted forms.',
  UNSAFE_PATH: 'The path is outside the approved workspace or crosses a link.',
  ALREADY_EXISTS: 'A plan already exists. Keep it or move it aside manually before writing a replacement.',
  DISABLED: 'This module is disabled in the bridge configuration.',
  UNKNOWN_MODULE: 'Select an existing bridge module.',
  UNAVAILABLE: 'The required application or interface is unavailable.',
  NOT_INSTALLED: 'No installation was detected in the checked locations.',
  INTERFACE_UNVERIFIED: 'No compatible isolated interface has been verified.',
  NOT_STARTED: 'Start this adapter before submitting work.',
  NOT_READY: 'There is no outstanding reply for that request.',
  BUSY: 'An earlier task or lifecycle operation is still active.',
  TASK_REJECTED: 'Supply a short non-sensitive text task without file references.',
  NO_MODEL: 'No default model in the isolated agent profile. Provider setup must remain private.',
  LOGIN_REQUIRED: 'The agent requires private account setup. The bridge cannot accept credentials.',
  PROCESS_FAILED: 'The isolated child exited unsuccessfully.',
  PROCESS_TIMEOUT: 'The bounded child operation timed out.',
  CANCELLED: 'The bridge stopped its own child operation.',
  OUTPUT_LIMIT: 'Child output exceeded the allowed size.',
  PROTOCOL_ERROR: 'The expected structured reply was absent or invalid.',
  UNSAFE_BIND: 'Flock must be the sole owner of 127.0.0.1:47200 with no other binding on that port.',
  HEALTH_UNVERIFIED: 'The expected Flock health response could not be verified.',
  URL_INVALID: 'Use a bare HTTPS origin on an approved ngrok domain with one DNS label.',
  CONFIG_MISMATCH: 'Only the generated least-privilege v3 endpoint definition is accepted.',
  NETWORK_FAILED: 'The bounded health check failed.',
  IO_ERROR: 'A workspace or discovery operation failed.',
});
export class BridgeError extends Error {
  constructor(code) {
    if (!Object.hasOwn(messages, code)) code = 'IO_ERROR';
    super(messages[code]);
    this.name = 'BridgeError';
    this.code = code;
    this.retryable = ['CONFIG_BUSY', 'BUSY', 'PROCESS_TIMEOUT', 'NETWORK_FAILED'].includes(code);
  }
  toJSON() {
    return {code: this.code, message: this.message, retryable: this.retryable,
      ...(Number.isInteger(this.exitCode) ? {exitCode: this.exitCode} : {}),
      ...(this.diagnostic === 'No default model' ? {diagnostic: 'No default model'} : {})};
  }
}
export function fail(code) { throw new BridgeError(code); }
export function guard(condition, code) { if (!condition) fail(code); }
export const safeError = err => err instanceof BridgeError ? err : new BridgeError('IO_ERROR');
