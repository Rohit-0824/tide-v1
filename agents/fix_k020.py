with open('test_research_leakage_contracts.py', encoding='utf-8') as f:
    content=f.read()
content=content.replace('from datetime import date\n','')
old = '''        assert "submit_order" not in src.lower() or "simulation" in src.lower()
        assert "broker" not in src.lower() or "simulation" in src.lower()'''
new = '''        assert "submit_order(" not in src.lower()
        assert "place_order(" not in src.lower()
        assert "broker" not in src.lower()'''
content=content.replace(old,new)
with open('test_research_leakage_contracts.py','w',encoding='utf-8') as f:
    f.write(content)
print('done')
