"""Register an immutable candidate before isolated validation or sealed holdout.
The original lab remains the fixed compatibility comparator, not a market-aware
execution engine. Every result remains unqualified until independent review.
"""
import argparse
from contextlib import contextmanager
import datetime as dt
import hashlib
import json
import os
import uuid
from pathlib import Path

from evaluate import (evaluate, file_sha256, manifest, prebuilt_agent, require,
                      BOOTSTRAP_SEED, BOOTSTRAP_RESAMPLES)

ROOT=Path(__file__).resolve().parent.parent
MAX_SPEC_BYTES=16384
MAX_REGISTRY_ATTEMPTS=2000
REQUIRED_TEXT=('candidate_id','instrument_id','asset_class','currency','data_classification',
               'decoder_version','clock_precision','sequence_capability','fee_policy',
               'matcher_assumptions','model_version','quality_omissions','session_completeness','session_calendar_version')


def read_json(path,limit):
    with path.open('rb') as stream:
        contents=stream.read(limit+1)
    require(len(contents)<=limit,'manifest exceeds byte bound')
    value=json.loads(contents)
    require(isinstance(value,dict),'manifest must be an object')
    return value


def canonical(value):
    return json.dumps(value,sort_keys=True,separators=(',',':'),ensure_ascii=False,allow_nan=False).encode('utf8')


def digest(value):
    return hashlib.sha256(canonical(value)).hexdigest()


def write_new(path,value):
    with path.open('xb') as stream:
        stream.write(canonical(value)+b'\n')
        stream.flush()
        os.fsync(stream.fileno())


def hex_digest(value):
    return isinstance(value,str) and len(value)==64 and all(char in '0123456789abcdef' for char in value)


def validate_spec(spec):
    require(spec.get('schema')==1,'unsupported experiment schema')
    for key in REQUIRED_TEXT:
        require(isinstance(spec.get(key),str) and 0<len(spec[key])<=1024,f'missing/invalid {key}')
    require(spec['asset_class']=='NSE_CASH_EQUITY' and spec['currency']=='INR','unsupported research profile')
    require(spec['data_classification']=='TOP_OF_BOOK','six-column evaluator requires top-of-book classification')
    require(spec['clock_precision']=='REPORTED_MILLISECONDS','CSV clock precision must remain reported milliseconds')
    require(spec['sequence_capability']=='UNAVAILABLE','six-column CSV does not carry source sequence')
    require(type(spec.get('tick_p')) is int and 1<=spec['tick_p']<=10000,'invalid tick')
    require(spec.get('lot_size_shares')==1 and spec.get('price_scale')==100,'unsupported price/lot domain')
    permissions=spec.get('permission')
    require(isinstance(permissions,dict),'permission provenance required')
    require(permissions.get('classification') in ('SYNTHETIC','PRIVATE_AUTHORIZED'),'unsupported permission classification')
    require(permissions.get('allowed_use')=='PRIVATE_OFFLINE_RESEARCH','dataset not declared eligible for private research')
    require(isinstance(permissions.get('source'),str) and bool(permissions['source']),'dataset source required')
    require(hex_digest(permissions.get('terms_sha256')),'terms snapshot SHA-256 required')


def split_manifest(development,validation,holdout):
    splits={name:manifest(path) for name,path in [('development',development),('validation',validation),('holdout',holdout)]}
    require(splits['development'][-1][1]<splits['validation'][0][1]<splits['holdout'][0][1],
            'chronological split overlap')
    require(splits['validation'][-1][1]<splits['holdout'][0][1],'validation overlaps holdout')
    hashes=set()
    output={}
    for name,rows in splits.items():
        entries=[]
        for _,date,sha in rows:
            require(sha not in hashes,'duplicate session content across splits')
            hashes.add(sha)
            entries.append(dict(date=date.isoformat(),sha256=sha))
        output[name]=entries
    return output


def registered_attempts(registry):
    count=0
    for path in registry.glob('attempt-*'):
        require(count<MAX_REGISTRY_ATTEMPTS,'experiment registry exceeds bound')
        count+=1
        require(path.is_dir() and not path.is_symlink(),'invalid registry attempt path')
        yield path,read_json(path/'manifest.json',2*1024*1024)


@contextmanager
def registry_guard(registry):
    # OS-backed nonblocking advisory lock. A crashed process does not leave a
    # live lock; only the manifest entries persist. Hold through registration.
    with (registry/'.registration.lock').open('a+b') as handle:
        handle.seek(0,os.SEEK_END)
        if handle.tell()==0:
            handle.write(b'0')
            handle.flush()
        handle.seek(0)
        if os.name=='nt':
            import msvcrt
            msvcrt.locking(handle.fileno(),msvcrt.LK_NBLCK,1)
        else:
            import fcntl
            fcntl.flock(handle.fileno(),fcntl.LOCK_EX|fcntl.LOCK_NB)
        try:
            yield
        finally:
            handle.seek(0)
            if os.name=='nt':
                msvcrt.locking(handle.fileno(),msvcrt.LK_UNLCK,1)
            else:
                fcntl.flock(handle.fileno(),fcntl.LOCK_UN)


def register_and_run(spec,development,validation,holdout,registry,stage):
    validate_spec(spec)
    require(stage in ('validation','holdout'),'invalid experiment stage')
    registry=registry.resolve()
    if spec['permission']['classification']=='PRIVATE_AUTHORIZED':
        require(not registry.is_relative_to(ROOT),'private experiments must stay outside the source repository')
    registry.mkdir(parents=True,exist_ok=True)
    splits=split_manifest(development,validation,holdout)
    engine=file_sha256(prebuilt_agent())
    code={name:file_sha256(ROOT/name) for name in ('agents/evaluate.py','agents/experiments.py','lab/src/agents.rs','lab/src/lib.rs','lab/src/bin/agents.rs')}
    identity=dict(spec=spec,splits=splits,engine_sha256=engine,code_sha256=code,
                  bootstrap=dict(seed=BOOTSTRAP_SEED,resamples=BOOTSTRAP_RESAMPLES),
                  method='frozen-development-by-complete-session')
    candidate_hash=digest(identity)
    holdout_hashes={row['sha256'] for row in splits['holdout']}
    with registry_guard(registry):
        validated=False
        for prior_path,prior in registered_attempts(registry):
            if stage!='holdout':
                continue
            if prior['stage']=='validation' and prior['candidate_sha256']==candidate_hash and (prior_path/'result.json').is_file():
                prior_result=read_json(prior_path/'result.json',16*1024*1024)
                validated |= prior_result.get('candidate_sha256')==candidate_hash and prior_result.get('status')=='COMPLETED'
            if prior['stage']=='holdout':
                prior_hashes={row['sha256'] for row in prior['identity']['splits']['holdout']}
                require(not holdout_hashes.intersection(prior_hashes),'holdout already attempted; sealed status lost')
        if stage=='holdout':
            require(validated,'frozen candidate requires a completed validation attempt before holdout')
        attempt=registry/f'attempt-{uuid.uuid4().hex}'
        attempt.mkdir()
        receipt=dict(schema=1,candidate_sha256=candidate_hash,identity=identity,stage=stage,
                     created_utc=dt.datetime.now(dt.timezone.utc).isoformat(),
                     permission_verification='OPERATOR_DECLARED',strategy_qualification='UNQUALIFIED')
        write_new(attempt/'manifest.json',receipt)
    # The attempt exists before execution. Each completed session is appended
    # durably, including losing, locked, or unresolved reports. A failed or
    # interrupted attempt is preserved instead of silently discarded.
    try:
        target=validation if stage=='validation' else holdout
        with (attempt/'sessions.jsonl').open('xb') as sessions:
            def record(row):
                sessions.write(canonical(row)+b'\n')
                sessions.flush()
                os.fsync(sessions.fileno())
            result=evaluate(development,target,spec['tick_p'],on_session=record)
        require(result['engine_sha256']==engine,'engine changed after candidate registration')
        require(split_manifest(development,validation,holdout)==splits,'registered dataset changed')
        require(all(file_sha256(ROOT/name)==value for name,value in code.items()),'registered code changed')
        write_new(attempt/'result.json',dict(status='COMPLETED',candidate_sha256=candidate_hash,
                  session_log_sha256=file_sha256(attempt/'sessions.jsonl'),report=result,
                  strategy_qualification='UNQUALIFIED'))
    except (ValueError,OSError,KeyError,TypeError,OverflowError) as error:
        write_new(attempt/'failure.json',dict(status='FAILED',candidate_sha256=candidate_hash,
                  reason=str(error),strategy_qualification='UNQUALIFIED'))
        raise
    return attempt


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('spec',type=Path)
    parser.add_argument('development',type=Path)
    parser.add_argument('validation',type=Path)
    parser.add_argument('holdout',type=Path)
    parser.add_argument('registry',type=Path)
    parser.add_argument('--stage',choices=('validation','holdout'),required=True)
    args=parser.parse_args()
    try:
        attempt=register_and_run(read_json(args.spec,MAX_SPEC_BYTES),args.development,args.validation,args.holdout,args.registry,args.stage)
        print(attempt)
    except (ValueError,OSError,KeyError,TypeError,OverflowError) as error:
        parser.error(str(error))


if __name__=='__main__':
    main()
