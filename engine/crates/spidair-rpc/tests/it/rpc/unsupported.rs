//! Commands the engine cannot perform yet: each answers a failure that names the missing feature, echoing the id.
//! (`set_auto_retry` with `enabled: true` is one: the engine has no retry to switch on.)

use serde_json::json;

use super::harness::mock_rig;

#[tokio::test]
async fn every_unsupported_command_fails_with_a_clear_message() {
    let (mut rig, _mock) = mock_rig(Vec::new()).await;
    let cases = [
        (
            r#"{"id":"1","type":"set_auto_retry","enabled":true}"#,
            "1",
            "set_auto_retry",
            "automatic retry",
        ),
        (
            r#"{"id":"3","type":"set_steering_mode","mode":"all"}"#,
            "3",
            "set_steering_mode",
            "selectable steering modes",
        ),
        (
            r#"{"id":"4","type":"set_follow_up_mode","mode":"all"}"#,
            "4",
            "set_follow_up_mode",
            "selectable follow-up modes",
        ),
    ];
    for (line, id, command, feature) in cases {
        let reply = rig.client.call(line).await;
        assert_eq!(
            reply,
            json!({"id": id, "type": "response", "command": command, "success": false,
            "error": format!(
                "{command} is not supported by the spidair engine yet: {feature} is not implemented"
            )}),
            "{line}"
        );
    }
}
