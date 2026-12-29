with open('test_research_leakage_contracts.py', encoding='utf-8') as f:
    content=f.read()
old = '''            with self.assertRaises(ValueError):
                exp.split_manifest(dev, val, hold)

    def test_duplicate_sha_across_splits_rejected(self):'''
new = '''            with self.assertRaisesRegex(ValueError, "chronological split overlap"):
                exp.split_manifest(dev, val, hold)

    def test_duplicate_sha_across_splits_rejected(self):'''
content=content.replace(old,new,1)
# fix holdout overlap test too
old2 = '''            with self.assertRaises(ValueError):
                exp.split_manifest(dev, val, hold)


class TestPreregistrationImmutability'''
new2 = '''            with self.assertRaisesRegex(ValueError, "chronological split overlap"):
                exp.split_manifest(dev, val, hold)


class TestPreregistrationImmutability'''
content=content.replace(old2,new2,1)
with open('test_research_leakage_contracts.py','w',encoding='utf-8') as f:
    f.write(content)
print('done')
