import tempfile
import unittest
from pathlib import Path
from demo import quotes
from evaluate import aggregate,evaluate,whole_session_bootstrap

class TestPeriods(unittest.TestCase):
    def test_win_is_not_return(self):
        r=aggregate([dict(flat=True,closed=10,wins=9,net_p=-2980,locked=False)])
        self.assertTrue(r['win_rate_at_least_90'])
        self.assertFalse(r['return_at_least_90'])
        self.assertEqual(r['return_pct'],-0.0596)
    def test_zero_trades(self):
        r=aggregate([dict(flat=True,closed=0,wins=0,net_p=0,locked=False)])
        self.assertIsNone(r['win_rate_at_least_90'])
    def test_bootstrap_is_seeded_and_single_session_is_unqualified(self):
        self.assertIsNone(whole_session_bootstrap([-1])['interval_p'])
        self.assertIsNone(whole_session_bootstrap([-1])['mean_daily_net_interval_p'])
        first=whole_session_bootstrap([1080,-3613])
        self.assertEqual(first,whole_session_bootstrap([1080,-3613]))
        self.assertEqual(first['resamples'],10000)
        self.assertEqual(first['interval_p'],[-7226,2160])
        self.assertEqual(first['mean_daily_net_interval_p'],[-3613,1080])
        self.assertEqual(whole_session_bootstrap([0,1,1,1])['mean_daily_net_interval_p'],[0.25,1])

    def test_period(self):
        with tempfile.TemporaryDirectory() as tmp:
            h=Path(tmp)/'history'
            t=Path(tmp)/'test'
            h.mkdir()
            t.mkdir()
            for i in range(5):
                (h/f'{i}.csv').write_text(quotes(i,[('strong',38)]*8),encoding='ascii')
            (t/'a.csv').write_text(quotes(6,[('strong',38)]),encoding='ascii')
            (t/'b.csv').write_text(quotes(7,[('strong',-9)]),encoding='ascii')
            result=evaluate(h,t,1)
            self.assertEqual(result['totals']['agents']['net_p'],-2533)
            self.assertEqual(result['totals']['agents']['end_of_day_drawdown_p'],3613)
            self.assertEqual(result['difference_p'],0)
            self.assertEqual(result['totals']['no_trade']['net_p'],0)
            self.assertEqual(result['uncertainty']['paired_difference']['interval_p'],[0,0])
            self.assertEqual(result['uncertainty']['paired_difference']['mean_daily_net_interval_p'],[0,0])
            self.assertEqual(len(result['engine_sha256']),64)
            self.assertEqual(result['strategy_qualification'],'UNQUALIFIED')
            self.assertEqual(result['mode'],'SIMULATION_ONLY')
            # Deterministic reproducibility: repeated evaluation matches exactly.
            repeated=evaluate(h,t,1)
            self.assertEqual(result['totals'],repeated['totals'])
            self.assertEqual(result['uncertainty'],repeated['uncertainty'])
            self.assertEqual(result['engine_sha256'],repeated['engine_sha256'])
            self.assertEqual(result['evaluator_sha256'],repeated['evaluator_sha256'])
            # Look-ahead / leakage rejection: test date <= history date fails closed.
            (t/'a.csv').write_text(quotes(4,[('strong',38)]),encoding='ascii')
            with self.assertRaisesRegex(ValueError,'overlap'):evaluate(h,t,1)
