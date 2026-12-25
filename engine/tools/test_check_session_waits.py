import unittest

from check_session_waits import violations


class SessionWaitsTest(unittest.TestCase):
    def test_an_unquoted_entry_name_in_a_session_read_is_flagged(self):
        code = 'wait_until("the entry", &engine, || {\n    session_text(&agent).contains("engine_restart")\n});\n'
        self.assertEqual(violations(code), [2])

    def test_the_quoted_json_form_is_not_flagged(self):
        code = 'assert!(session_files_text(&dir).contains("\\"engine_restart\\""));\n'
        self.assertEqual(violations(code), [])

    def test_the_helper_that_matches_the_json_form_is_not_flagged(self):
        code = 'wait_until("x", &engine, || holds_entry(&session_files_text(&agent), "engine_restart"));\n'
        self.assertEqual(violations(code), [])

    def test_a_contains_outside_a_session_read_is_not_flagged(self):
        code = 'let screen = term.screen();\nassert!(screen.contains("engine_restart"));\n'
        self.assertEqual(violations(code), [])

    def test_a_contains_in_a_later_statement_is_not_flagged(self):
        code = 'let text = session_text(&agent);\nassert!(screen.contains("engine_restart"));\n'
        self.assertEqual(violations(code), [])


if __name__ == "__main__":
    unittest.main()
