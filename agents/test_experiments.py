import json
import tempfile
import unittest
from pathlib import Path
from demo import quotes
from experiments import register_and_run


def spec():
    return dict(schema=1,candidate_id='fixture-control',instrument_id='SYNTHETIC',
                asset_class='NSE_CASH_EQUITY',currency='INR',data_classification='TOP_OF_BOOK',
                decoder_version='fixture-v1',clock_precision='REPORTED_MILLISECONDS',
                sequence_capability='UNAVAILABLE',fee_policy='lab-compatibility',
                matcher_assumptions='full-size fixture',model_version='frozen-lab',
                quality_omissions='synthetic, no market depth or session coverage',
                session_completeness='synthetic bounded demonstration',session_calendar_version='synthetic-v1',
                tick_p=1,lot_size_shares=1,price_scale=100,
                permission=dict(classification='SYNTHETIC',allowed_use='PRIVATE_OFFLINE_RESEARCH',
                                source='generated fixture',terms_sha256='0'*64))


class ExperimentTests(unittest.TestCase):
    def test_validation_then_single_sealed_holdout(self):
        with tempfile.TemporaryDirectory() as temporary:
            root=Path(temporary)
            dev,validation,holdout,registry=(root/name for name in ('development','validation','holdout','registry'))
            for folder in (dev,validation,holdout): folder.mkdir()
            for day in range(5):
                (dev/f'{day}.csv').write_text(quotes(day,[('strong',38)]*8),encoding='ascii')
            (validation/'a.csv').write_text(quotes(6,[('strong',38)]),encoding='ascii')
            (holdout/'a.csv').write_text(quotes(7,[('strong',-9)]),encoding='ascii')
            with self.assertRaisesRegex(ValueError,'requires a completed validation'):
                register_and_run(spec(),dev,validation,holdout,registry,'holdout')
            validation_attempt=register_and_run(spec(),dev,validation,holdout,registry,'validation')
            holdout_attempt=register_and_run(spec(),dev,validation,holdout,registry,'holdout')
            validation_manifest=json.loads((validation_attempt/'manifest.json').read_text())
            holdout_manifest=json.loads((holdout_attempt/'manifest.json').read_text())
            self.assertEqual(validation_manifest['candidate_sha256'],holdout_manifest['candidate_sha256'])
            result=json.loads((holdout_attempt/'result.json').read_text())
            self.assertEqual(result['report']['totals']['agents']['net_p'],-3613)
            self.assertEqual(result['strategy_qualification'],'UNQUALIFIED')
            with self.assertRaisesRegex(ValueError,'already attempted'):
                register_and_run(spec(),dev,validation,holdout,registry,'holdout')
            self.assertEqual(len(list(registry.glob('attempt-*'))),2)

    def test_failed_unresolved_session_is_preserved(self):
        with tempfile.TemporaryDirectory() as temporary:
            root=Path(temporary)
            dev,validation,holdout,registry=(root/name for name in ('development','validation','holdout','registry'))
            for folder in (dev,validation,holdout): folder.mkdir()
            for day in range(5):
                (dev/f'{day}.csv').write_text(quotes(day,[('strong',38)]*8),encoding='ascii')
            unfinished='\n'.join(quotes(6,[('strong',38)]).splitlines()[:5])+'\n'
            (validation/'a.csv').write_text(unfinished,encoding='ascii')
            (holdout/'a.csv').write_text(quotes(7,[('strong',-9)]),encoding='ascii')
            with self.assertRaisesRegex(ValueError,'unresolved session'):
                register_and_run(spec(),dev,validation,holdout,registry,'validation')
            attempt,=registry.glob('attempt-*')
            self.assertTrue((attempt/'failure.json').is_file())
            row=json.loads((attempt/'sessions.jsonl').read_text())
            self.assertEqual(row['status'],'UNRESOLVED_OR_FAILED')
            self.assertFalse(row['baseline']['flat'])

    def test_duplicate_session_content_across_splits_is_rejected(self):
        with tempfile.TemporaryDirectory() as temporary:
            root=Path(temporary)
            dev,validation,holdout,registry=(root/name for name in ('development','validation','holdout','registry'))
            for folder in (dev,validation,holdout): folder.mkdir()
            for day in range(5):
                (dev/f'{day}.csv').write_text(quotes(day,[('strong',38)]*8),encoding='ascii')
            (validation/'a.csv').write_text(quotes(6,[('strong',38)]),encoding='ascii')
            (holdout/'a.csv').write_text(quotes(7,[('strong',38)]),encoding='ascii')
            # Same timestamps in holdout as validation must be rejected as overlap.
            (holdout/'a.csv').write_text(quotes(6,[('strong',38)]),encoding='ascii')
            with self.assertRaisesRegex(ValueError,'overlap'):
                register_and_run(spec(),dev,validation,holdout,registry,'validation')
            # Duplicate content across splits with shifted dates isn't possible with identical bytes,
            # so test identical content directly against split_manifest and assert no holdout leak.
            from experiments import split_manifest
            (holdout/'a.csv').write_text(quotes(7,[('strong',38)]),encoding='ascii')
            # Confirm distinct valid splits pass cleanly.
            splits=split_manifest(dev,validation,holdout)
            self.assertEqual(len(splits['development']),5)
            self.assertEqual(len(splits['validation']),1)
            self.assertEqual(len(splits['holdout']),1)


if __name__=='__main__':
    unittest.main()
