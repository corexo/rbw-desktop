// Runs as part of the page: offers Fastwarden's passkeys where the page asks
// the browser for one. The extension asks the user; whatever Fastwarden
// doesn't do goes to the browser, as if this weren't here.

(() => {
  const credentials = navigator.credentials;
  const PublicKeyCredential = window.PublicKeyCredential;
  if (!credentials || !PublicKeyCredential) return;
  const browserCreate = credentials.create.bind(credentials);
  const browserGet = credentials.get.bind(credentials);

  const encode = (source) => {
    if (!(source instanceof ArrayBuffer) && !ArrayBuffer.isView(source)) throw new TypeError("not bytes");
    const bytes = ArrayBuffer.isView(source)
      ? new Uint8Array(source.buffer, source.byteOffset, source.byteLength)
      : new Uint8Array(source);
    let text = "";
    for (const byte of bytes) text += String.fromCharCode(byte);
    return btoa(text).replace(/\+/g, "-").replace(/\//g, "_").replace(/=/g, "");
  };
  const decode = (text) =>
    Uint8Array.from(atob(text.replace(/-/g, "+").replace(/_/g, "/")), (letter) => letter.charCodeAt(0)).buffer;

  // The extension's answers, by the number of the call.
  const waiting = new Map();
  let calls = 0;
  document.addEventListener("fastwarden-answer", (event) => {
    const { call, ...answer } = JSON.parse(event.detail);
    const resolve = waiting.get(call);
    waiting.delete(call);
    resolve?.(answer);
  });
  // passkeys.js cancels the event to say it is there.
  const send = (message) =>
    !document.dispatchEvent(new CustomEvent("fastwarden-ask", { detail: JSON.stringify(message), cancelable: true }));

  // The extension's answer: a credential, an error, or neither, for the
  // browser to go on.
  function ask(message, signal) {
    return new Promise((resolve, reject) => {
      const call = ++calls;
      waiting.set(call, resolve);
      signal?.addEventListener("abort", () => {
        if (waiting.delete(call)) send({ call, type: "abort" });
        reject(signal.reason);
      }, { once: true });
      if (!send({ ...message, call })) {
        waiting.delete(call);
        resolve({});
      }
    });
  }

  // The browser asks only for a page that has the focus, which goes back to
  // it once the extension's window is closed.
  async function afterOurs(answer, browserCall) {
    if (answer.asked && !document.hasFocus()) {
      await new Promise((resolve) => {
        window.addEventListener("focus", resolve, { once: true });
        setTimeout(resolve, 2000);
      });
    }
    return browserCall();
  }

  // What the page gets: objects of the browser's own classes, with the
  // values of ours.
  function credential(made, kind, response, extensions) {
    const id = made.credentialId;
    const json = { ...response.json };
    Object.setPrototypeOf(response.values, kind.prototype);
    return Object.setPrototypeOf({
      id,
      rawId: decode(id),
      type: "public-key",
      authenticatorAttachment: "platform",
      response: response.values,
      getClientExtensionResults: () => extensions,
      toJSON: () => ({
        id, rawId: id, type: "public-key", authenticatorAttachment: "platform",
        clientExtensionResults: extensions, response: json,
      }),
    }, PublicKeyCredential.prototype);
  }

  function signedIn(made) {
    const { clientDataJSON, authenticatorData, signature, userHandle } = made;
    return credential(made, AuthenticatorAssertionResponse, {
      json: { clientDataJSON, authenticatorData, signature, ...(userHandle && { userHandle }) },
      values: {
        clientDataJSON: decode(clientDataJSON),
        authenticatorData: decode(authenticatorData),
        signature: decode(signature),
        userHandle: userHandle ? decode(userHandle) : null,
      },
    }, {});
  }

  function created(made, extensions) {
    const { clientDataJSON, attestationObject, authenticatorData, publicKey, publicKeyAlgorithm, transports } = made;
    return credential(made, AuthenticatorAttestationResponse, {
      json: { clientDataJSON, attestationObject, authenticatorData, publicKey, publicKeyAlgorithm, transports },
      values: {
        clientDataJSON: decode(clientDataJSON),
        attestationObject: decode(attestationObject),
        getAuthenticatorData: () => decode(authenticatorData),
        getPublicKey: () => decode(publicKey),
        getPublicKeyAlgorithm: () => publicKeyAlgorithm,
        getTransports: () => [...transports],
      },
    }, extensions);
  }

  // A sign-in the page offers beside its form: Fastwarden's offer and the
  // browser's stand next to each other, and the first one taken counts.
  async function suggested(options, message) {
    const done = new AbortController();
    const signal = options.signal ? AbortSignal.any([options.signal, done.signal]) : done.signal;
    const theirs = browserGet({ ...options, signal });
    const ours = ask({ ...message, suggested: true }, signal)
      .then((answer) => (answer.credential ? signedIn(answer.credential) : theirs));
    try {
      return await Promise.race([ours, theirs.catch(() => ours)]);
    } finally {
      done.abort();
    }
  }

  credentials.get = async (options) => {
    const asked = options?.publicKey;
    if (!asked || options.signal?.aborted || options.mediation === "silent") return browserGet(options);
    let message;
    try {
      message = {
        type: "get",
        rpId: asked.rpId ?? "",
        challenge: encode(asked.challenge),
        allow: (asked.allowCredentials ?? []).map(({ id }) => encode(id)),
        userVerification: asked.userVerification ?? "preferred",
      };
    } catch {
      return browserGet(options); // which says what is wrong with it
    }
    if (options.mediation === "conditional") return suggested(options, message);
    const answer = await ask(message, options.signal);
    return answer.credential ? signedIn(answer.credential) : afterOurs(answer, () => browserGet(options));
  };

  credentials.create = async (options) => {
    const asked = options?.publicKey;
    if (!asked || options.signal?.aborted || options.mediation === "conditional") return browserCreate(options);
    // a security key or phone is the browser's to ask for
    if (asked.authenticatorSelection?.authenticatorAttachment === "cross-platform") return browserCreate(options);
    let message;
    try {
      message = {
        type: "create",
        rpId: asked.rp.id ?? "",
        rpName: asked.rp.name ?? "",
        userId: encode(asked.user.id),
        userName: asked.user.name ?? "",
        userDisplayName: asked.user.displayName ?? "",
        challenge: encode(asked.challenge),
        algorithms: asked.pubKeyCredParams.map(({ alg }) => alg),
        exclude: (asked.excludeCredentials ?? []).map(({ id }) => encode(id)),
        userVerification: asked.authenticatorSelection?.userVerification ?? "preferred",
      };
    } catch {
      return browserCreate(options);
    }
    const answer = await ask(message, options.signal);
    if (answer.excluded) throw new DOMException("There is a passkey for this account already.", "InvalidStateError");
    if (!answer.credential) return afterOurs(answer, () => browserCreate(options));
    return created(answer.credential, asked.extensions?.credProps ? { credProps: { rk: true } } : {});
  };

  // Websites ask this before they offer passkeys at all.
  const browserHasOne = PublicKeyCredential.isUserVerifyingPlatformAuthenticatorAvailable?.bind(PublicKeyCredential);
  PublicKeyCredential.isUserVerifyingPlatformAuthenticatorAvailable = async () =>
    Boolean(await browserHasOne?.()) || Boolean((await ask({ type: "hello" })).ready);
})();
