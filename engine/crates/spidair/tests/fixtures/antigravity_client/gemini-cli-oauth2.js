// FAKE fixture in the shape of a global @google/gemini-cli install's dist/src/code_assist/oauth2.js. Not a real client.
const OAUTH_CLIENT_ID = '999999-fakefakefake.apps.googleusercontent.com';
const OAUTH_CLIENT_SECRET = 'FAKE-CLIENT-SECRET-0001';

function getOauthClient() {
	return new OAuth2Client(OAUTH_CLIENT_ID, OAUTH_CLIENT_SECRET);
}
