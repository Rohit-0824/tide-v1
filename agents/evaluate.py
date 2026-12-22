"""Compare frozen Tide agents against the baseline on later, untouched sessions."""
import argparse
import datetime as dt
import hashlib
import json
import random
import tempfile
import threading
from pathlib import Path
import subprocess

LAB=Path(__file__).resolve().parent.parent/'lab'
CAPITAL=5_000_000
MAX_SESSIONS=512
MAX_SESSION_BYTES=32*1024*1024
MAX_OUTPUT_BYTES=64*1024*1024
MAX_OUTPUT_LINE=16*1024
SESSION_TIMEOUT_SECONDS=60
BOOTSTRAP_SEED=20261219
BOOTSTRAP_RESAMPLES=10_000

def require(condition,message):
    if not condition:
        raise ValueError(message)

def manifest(folder):
    files=[]
    for p in folder.glob('*.csv'):
        require(len(files)<MAX_SESSIONS,'session count exceeds bound')
        files.append(p)
    files.sort()
    require(files,'need at least one CSV session per folder')
    result=[]
    prev=None
    for p in files:
        require(p.is_file() and not p.is_symlink() and p.suffix=='.csv','regular lowercase .csv files only')
        require(p.stat().st_size<=MAX_SESSION_BYTES,'session exceeds byte bound')
        with p.open('rb') as stream:
            require(stream.readline(257).rstrip()==b'now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty','wrong CSV schema')
            first=int(stream.readline(257).split(b',')[0])
            day=dt.date(1970,1,1)+dt.timedelta(days=(first+19_800_000)//86_400_000)
            require(prev is None or day>prev,'session dates must increase in filename order')
            prev=day
            stream.seek(0)
            digest=bounded_file_sha256(stream,MAX_SESSION_BYTES)
        result.append((p,day,digest))
    return result

def aggregate(days):
    net=wins=closed=peak=dd=0
    for r in days:
        require(r['flat'],'open positions invalidate the comparison')
        net+=r['net_p']
        closed+=r['closed']
        wins+=r['wins']
        peak=max(net,peak)
        dd=max(dd,peak-net)
        require(CAPITAL+net>=1_250_000,'equity too low for fixed-size sessions')
    return dict(days=len(days),trades=closed,wins=wins,
                win_pct=round(100*wins/closed,4) if closed else None,
                win_rate_at_least_90=10*wins>=9*closed if closed else None,
                net_p=net,end_of_day_drawdown_p=dd,
                return_pct=round(net*100/CAPITAL,6),return_at_least_90=10*net>=9*CAPITAL,
                positive_days=sum(r['net_p']>0 for r in days),
                trading_days=sum(r['closed']>0 for r in days),
                locked_days=sum(r['locked'] for r in days))

def prebuilt_agent():
    candidates=(
        LAB/'target'/'x86_64-pc-windows-gnu'/'debug'/'agents.exe',
        LAB/'target'/'debug'/'agents.exe',
    )
    for executable in candidates:
        if executable.is_file() and not executable.is_symlink():
            return executable.resolve()
    require(False,
            'prebuilt lab agents executable unavailable; build it with the guarded offline build first')


def bounded_file_sha256(stream,limit):
    digest=hashlib.sha256()
    total=0
    for chunk in iter(lambda: stream.read(65536),b''):
        total+=len(chunk)
        require(total<=limit,'file exceeds byte bound')
        digest.update(chunk)
    return digest.hexdigest()


def file_sha256(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream,'sha256').hexdigest()


def run_session(executable,history,tick,stream):
    # Execute the already built offline lab without a Cargo process, shell,
    # network or account state. A watchdog bounds an unresponsive child, and
    # stdout is consumed incrementally so malformed output cannot grow memory.
    args=[str(executable),str(tick),str(history.resolve())]
    with tempfile.TemporaryFile() as errors:
        with subprocess.Popen(args,cwd=LAB,stdin=stream,stdout=subprocess.PIPE,stderr=errors) as proc:
            expired=threading.Event()
            def stop_child():
                if proc.poll() is None:
                    expired.set()
                    proc.kill()
            watchdog=threading.Timer(SESSION_TIMEOUT_SECONDS,stop_child)
            watchdog.start()
            try:
                summaries={}
                result=None
                output_bytes=0
                while True:
                    line=proc.stdout.readline(MAX_OUTPUT_LINE+1)
                    if not line:
                        break
                    output_bytes+=len(line)
                    require(len(line)<=MAX_OUTPUT_LINE and output_bytes<=MAX_OUTPUT_BYTES,
                            'lab output exceeds bound')
                    result=json.loads(line)
                    if result['type']=='summary':
                        policy=result['policy']
                        require(policy not in summaries,'duplicate policy summary')
                        summaries[policy]=result
                code=proc.wait()
                require(not expired.is_set(),'lab session deadline exceeded')
                complete=code==0 and result=={'type':'end','status':'COMPLETE'} and set(summaries)=={'agents','baseline'}
                return summaries,complete,code
            finally:
                watchdog.cancel()
                if proc.poll() is None:
                    proc.kill()
                    proc.wait()
                watchdog.join()


def whole_session_bootstrap(values,seed=BOOTSTRAP_SEED):
    """Paired whole-session bootstrap for total and mean daily net."""
    if len(values)<2:
        return dict(seed=seed,resamples=0,session_count=len(values),interval_p=None,
                    mean_daily_net_interval_p=None)
    rng=random.Random(seed)
    count=len(values)
    totals=sorted(sum(values[rng.randrange(count)] for _ in range(count)) for _ in range(BOOTSTRAP_RESAMPLES))
    lower,upper=totals[250],totals[9749]
    return dict(seed=seed,resamples=BOOTSTRAP_RESAMPLES,session_count=count,
                interval_p=[lower,upper],mean_daily_net_interval_p=[lower/count,upper/count])


def evaluate(history,test,tick,on_session=None):
    require(isinstance(tick,int) and not isinstance(tick,bool) and 1<=tick<=10000,'invalid tick')
    h=manifest(history)
    t=manifest(test)
    require(h[-1][1]<t[0][1],'overlap or leakage between training and test sessions')
    executable=prebuilt_agent()
    engine_hash=file_sha256(executable)
    records=[]
    for p,day,digest in t:
        try:
            with p.open('rb') as stream:
                summaries,complete,code=run_session(executable,history,tick,stream)
        except (ValueError,OSError,KeyError,TypeError) as error:
            if on_session is not None:
                on_session(dict(date=day.isoformat(),sha256=digest,status='FAILED',reason=str(error)))
            raise
        record=dict(date=day.isoformat(),sha256=digest,status='COMPLETE' if complete else 'UNRESOLVED_OR_FAILED',lab_exit=code,**summaries)
        records.append(record)
        if on_session is not None:
            on_session(record)
        require(complete,f'invalid or unresolved session {day}')
    require(manifest(history)==h and manifest(test)==t,'inputs changed during evaluation')
    require(file_sha256(executable)==engine_hash,'lab executable changed during evaluation')
    totals={k:aggregate([r[k] for r in records]) for k in ['agents','baseline']}
    totals['no_trade']=aggregate([dict(flat=True,closed=0,wins=0,net_p=0,locked=False) for _ in records])
    uncertainty={
        'agents_net':whole_session_bootstrap([r['agents']['net_p'] for r in records]),
        'baseline_net':whole_session_bootstrap([r['baseline']['net_p'] for r in records]),
        'paired_difference':whole_session_bootstrap([r['agents']['net_p']-r['baseline']['net_p'] for r in records]),
    }
    return dict(mode='SIMULATION_ONLY',period=f'{t[0][1]} through {t[-1][1]}',tick_p=tick,capital_p=CAPITAL,
                fixed_quantity=100,history=[(str(d),sha) for _,d,sha in h],
                sessions=records,totals=totals,uncertainty=uncertainty,
                engine_sha256=engine_hash,evaluator_sha256=file_sha256(Path(__file__)),
                strategy_qualification='UNQUALIFIED',
                difference_p=totals['agents']['net_p']-totals['baseline']['net_p'])


if __name__=='__main__':
    ap=argparse.ArgumentParser(description=__doc__)
    ap.add_argument('history',type=Path)
    ap.add_argument('test',type=Path)
    ap.add_argument('tick_p',type=int)
    args=ap.parse_args()
    try:
        print(json.dumps(evaluate(args.history,args.test,args.tick_p),indent=2))
    except (ValueError,OSError,OverflowError) as exc:
        ap.error('DISCARD_RUN '+str(exc))
