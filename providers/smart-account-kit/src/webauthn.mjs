function requireWebAuthnFunction(webAuthn, name) {
  if (!webAuthn || typeof webAuthn[name] !== 'function') {
    throw new TypeError(`webAuthn.${name} is required`);
  }
  return webAuthn[name].bind(webAuthn);
}

/**
 * Force user verification for every passkey operation.
 *
 * The reviewed Protocol 27 WebAuthn verifier rejects assertions without the UV
 * authenticator flag. Fresnica requires user verification for registration,
 * discovery authentication and transaction signing, including with injected
 * WebAuthn adapters.
 */
export function requireUserVerification(webAuthn) {
  const startRegistration = requireWebAuthnFunction(webAuthn, 'startRegistration');
  const startAuthentication = requireWebAuthnFunction(webAuthn, 'startAuthentication');

  return Object.freeze({
    async startRegistration({ optionsJSON }) {
      return startRegistration({
        optionsJSON: {
          ...optionsJSON,
          authenticatorSelection: {
            ...optionsJSON?.authenticatorSelection,
            userVerification: 'required',
          },
        },
      });
    },

    async startAuthentication({ optionsJSON }) {
      return startAuthentication({
        optionsJSON: {
          ...optionsJSON,
          userVerification: 'required',
        },
      });
    },
  });
}

export async function defaultRequiredUserVerificationWebAuthn() {
  const browser = await import('@simplewebauthn/browser');
  return requireUserVerification({
    startRegistration: browser.startRegistration,
    startAuthentication: browser.startAuthentication,
  });
}
