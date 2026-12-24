// Fake of the core's sign-in: resolves at once, offline.
export async function signIn(
  _clientName: string,
  _opts?: { signal?: AbortSignal },
): Promise<{ models: { id: string; name: string }[] }> {
  return {
    models: [
      { id: "echo", name: "Echo" },
      { id: "echo-vision", name: "Echo Vision" },
      { id: "echo-signed-in", name: "Echo Signed In" },
    ],
  };
}
