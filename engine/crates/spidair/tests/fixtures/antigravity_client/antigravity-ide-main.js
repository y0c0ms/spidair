// FAKE fixture in the shape of an installed Antigravity IDE's resources/app/out/main.js: the OAuth module's constants,
// minified, with a second pair for the alternate flow. Not real clients.
(function () {
  var unrelated = "https://example.invalid/not-a-client";
  "out-build/vs/platform/cloudCode/common/oauthClient.js", function () {
    let X = "999999-fakefakefake.apps.googleusercontent.com", Y = "GOCSPX-fakefakefake0001",
      Z = "777777-fakealtfake.apps.googleusercontent.com", W = "GOCSPX-fakealtfake0002";
    return { X, Y, Z, W, unrelated };
  };
})();
