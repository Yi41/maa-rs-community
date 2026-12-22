//! Property tests for the free-text redactor used by diagnostics and sample candidates.

use maa_agent::diagnose::mask_text;
use proptest::prelude::*;

proptest! {
    #[test]
    fn generated_secrets_never_survive_masking(secret in "[A-Za-z0-9]{8,32}") {
        let inputs = [
            format!("token={secret}"),
            format!("access_token={secret}"),
            format!("ai_write_key={secret}"),
            format!("MAA_RS_AI_WRITE_KEY={secret}"),
            format!("Authorization: Bearer {secret}"),
        ];
        for input in inputs {
            let masked = mask_text(&input);
            prop_assert!(!masked.contains(&secret), "leaked {secret} from {input}: {masked}");
            prop_assert!(masked.contains("***"), "{masked}");
        }
    }

    #[test]
    fn generated_paths_never_survive_masking(seg in "[A-Za-z0-9_]{3,12}") {
        for input in [
            format!("/home/{seg}/secret.txt"),
            format!("C:\\Users\\{seg}\\AppData\\secret.png"),
            format!("file:///home/{seg}/x.png"),
            format!("截图C:\\Users\\{seg}\\secret.png"),
        ] {
            let masked = mask_text(&input);
            prop_assert!(masked.contains("<path>"), "{masked}");
            prop_assert!(!masked.contains(&seg), "leaked {seg} from {input}: {masked}");
            prop_assert!(!masked.contains("secret"), "leaked file name from {input}: {masked}");
        }
    }

    #[test]
    fn long_numeric_ids_never_survive_masking(digits in "[0-9]{12,24}") {
        let masked = mask_text(&digits);
        prop_assert_eq!(masked, "<id>");
    }

    #[test]
    fn game_text_numbers_and_stage_names_are_preserved(
        current in 0u64..=999u64,
        max in 1u64..=999u64,
    ) {
        let text = format!("理智 {current}/{max} 1-7 OPERATION 1-7 开始行动");
        prop_assert_eq!(mask_text(&text), text);
    }
}
