// FAKE fixture in the syntax of omp's registry/oauth/google-antigravity.ts. Not a real client.
const decode = (s: string) => atob(s);
const CLIENT_ID = decode(
	"OTk5OTk5LWZha2VmYWtlZmFrZS5hcHBzLmdvb2dsZXVzZXJjb250ZW50LmNvbQ==",
);
const CLIENT_SECRET = decode("RkFLRS1DTElFTlQtU0VDUkVULTAwMDE=");

async function exchange(code: string) {
	return fetch("https://oauth2.example/token", {
		body: new URLSearchParams({
			client_id: CLIENT_ID,
			client_secret: CLIENT_SECRET,
			code,
		}),
	});
}
