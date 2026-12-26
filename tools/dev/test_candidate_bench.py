import runpy
import unittest
from pathlib import Path


bench = runpy.run_path(str(Path(__file__).with_name("candidate-bench.py")))


class PredictionValidationTests(unittest.TestCase):
    def test_target_must_follow_active_suffix(self):
        for scenario, mechanism in (
            ("prediction-learned", "learned-bigram"),
            ("prediction-fusion", "fusion"),
        ):
            case = {
                "scenario": scenario,
                "mechanisms": [mechanism],
                "split": "regression",
                "domain": "daily-chat",
                "left_context": "我想打开",
                "expected": "设置",
            }
            target = {"previous_word": "打开", "text": "设置"}
            distractor = {"previous_word": "关闭", "text": "设置"}
            for events in (
                [distractor],
                [dict(target, repeat=0)],
                [dict(target, token_path=[{"text": "设"}, {"text": "置"}])],
                [dict(target, previous_word="开"), dict(target, text="文件")],
            ):
                with self.subTest(scenario=scenario, events=events):
                    with self.assertRaises(bench["ValidationError"]):
                        bench["normalize_prediction"](dict(case, learning_events=events))
            bench["normalize_prediction"](dict(case, learning_events=[target, distractor]))


if __name__ == "__main__":
    unittest.main()
