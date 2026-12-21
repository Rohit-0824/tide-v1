"""Offline scripted scenarios for Tide. Generates demonstration data, never backtest evidence."""
import json
import subprocess
import tempfile
from evaluate import prebuilt_agent, SESSION_TIMEOUT_SECONDS
from pathlib import Path

ROOT=Path(__file__).resolve().parent
LAB=ROOT.parent/'lab'
HEADER='now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty'
def quotes(day,events):
    rows=[HEADER]
    for i,(kind,move) in enumerate(events):
        start=1797222600000+day*86400000+i*6000
        speed=100 if kind!='slow' else 310
        size={'strong':500,'slow':200,'thin':200,'unseen':300}[kind]
        first=9997 if kind!='unseen' else 9985
        for ms,bid in [(0,first),(speed,9998),(2*speed,9999),(2*speed+100,9999),
                       (2*speed+200,10000+move),(2*speed+300,10000+move)]:
            t=start+ms
            rows.append(f'{t},{t},{bid},{bid+1},{size},100')
    return '\n'.join(rows)+'\n'

def run(path,rows):
    output=subprocess.check_output([str(prebuilt_agent()),'1',str(path)],
                                    cwd=LAB,text=True,input=rows,timeout=SESSION_TIMEOUT_SECONDS)
    parsed=[json.loads(line) for line in output.splitlines()]
    assert parsed[-1]['status']=='COMPLETE'
    return parsed

def demo():
    with tempfile.TemporaryDirectory() as tmp:
        folder=Path(tmp)
        scenarios=[run(folder,quotes(21,[('strong',38)]))]
        # Twenty fictional sessions. Weak slow signals always lose in this manufactured sample.
        for day in range(20):
            training=[('strong',38)]*4+[('slow',-9)]*2
            if day==16: training[2]=('strong',-9)
            (folder/f'{day:02}.csv').write_text(quotes(day,training),encoding='ascii')
        scenarios.append(run(folder,quotes(21,[('strong',38),('slow',-9),('strong',38),('unseen',38),
                                             ('strong',-9),('slow',-9),('strong',38)])))
        scenarios.append(run(folder,quotes(22,[('strong',38)]*9+[('strong',-100)])))
        scenarios.append(run(folder,quotes(23,[('strong',-9),('strong',-9),('strong',38)])))
        scenarios.append(run(folder,quotes(24,[('slow',38),('slow',38),('strong',-9)])))
    assert scenarios[0][-2]['win_rate_bp'] is None
    assert scenarios[1][-2]['closed']==4
    assert scenarios[2][-2]['win_rate_bp']==9000 and scenarios[2][-2]['net_p']<0
    assert scenarios[3][-2]['loss_pause'] and scenarios[3][-2]['closed']==2
    assert scenarios[4][-2]['net_p']<scenarios[4][-3]['net_p']
    payload=json.dumps(scenarios,separators=(',',':')).replace('<',r'\u003c')
    page=(ROOT/'report.in').read_text(encoding='utf8').replace('/*RESULTS*/',payload)
    (ROOT/'index.html').write_text(page,encoding='utf8')
    for i,rows in enumerate(scenarios):
        print(f'Synthetic {i} | baseline {rows[-3]["net_p"]}p | agents {rows[-2]["net_p"]}p | wins {rows[-2]["wins"]}/{rows[-2]["closed"]}')
if __name__=='__main__':
    demo()
