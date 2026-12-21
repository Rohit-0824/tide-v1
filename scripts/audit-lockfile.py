"""Offline preliminary RustSec OSV audit of a locked Cargo workspace.
The snapshot is acquired separately from RustSec and read without extraction.
This reports all lock matches, including other-platform or informational advisories;
release-specific exploitability and an independent audit still require validation.
"""
import argparse
import hashlib
import json
import re
import subprocess
import tomllib
import zipfile
from pathlib import Path

SEMVER=re.compile(r'^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-([0-9A-Za-z.-]+))?(?:\+[0-9A-Za-z.-]+)?$')


def semver(value):
    if value=='0':
        return (-1,0,0,0,())  # OSV introduced=0 sentinel
    match=SEMVER.fullmatch(value)
    if not match:
        raise ValueError(f'unsupported SemVer {value}')
    major,minor,patch,pre=match.groups()
    components=() if pre is None else tuple((0,int(part)) if part.isdigit() else (1,part) for part in pre.split('.'))
    return (int(major),int(minor),int(patch),int(pre is None),components)


def affected_version(version,affected):
    if version in affected.get('versions',[]):
        return True
    current=semver(version)
    for interval in affected.get('ranges',[]):
        if interval['type']!='SEMVER':
            raise ValueError(f'unsupported range type {interval["type"]}')
        start=None
        for event in interval['events']:
            if len(event)!=1:
                raise ValueError('unsupported range event')
            kind,bound=next(iter(event.items()))
            point=semver(bound)
            if kind=='introduced':
                if start is not None:
                    raise ValueError('unclosed affected interval')
                start=point
            elif kind in ('fixed','last_affected','limit'):
                if start is None:
                    raise ValueError('affected range missing introduced event')
                if start<=current and (current<=point if kind=='last_affected' else current<point):
                    return True
                start=None
            else:
                raise ValueError(f'unsupported range event {kind}')
        if start is not None and start<=current:
            return True
    if not affected.get('versions') and not affected.get('ranges'):
        raise ValueError('missing affected version ranges')
    return False


def sha(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream,'sha256').hexdigest()


def scan(manifest,snapshot):
    lock_path=manifest.parent/'Cargo.lock'
    locked=tomllib.loads(lock_path.read_text(encoding='utf8'))['package']
    registry=[p for p in locked if p.get('source')=='registry+https://github.com/rust-lang/crates.io-index']
    metadata=json.loads(subprocess.check_output(['cargo','metadata','--manifest-path',str(manifest),'--locked','--offline','--format-version','1','--filter-platform','x86_64-pc-windows-gnu']))
    resolved={node['id'] for node in metadata['resolve']['nodes']}
    by_identity={(p['name'],p['version']):p for p in metadata['packages'] if p['id'] in resolved}
    inventory=[]
    for p in sorted(locked,key=lambda p:(p['name'],p['version'])):
        meta=by_identity.get((p['name'],p['version']),{})
        inventory.append(dict(name=p['name'],version=p['version'],source=p.get('source','workspace'),
                              checksum=p.get('checksum'),license=meta.get('license'),msrv=meta.get('rust_version'),
                              target_resolved=bool(meta)))
    by_name={}
    for package in registry:
        by_name.setdefault(package['name'],[]).append(package['version'])
    findings=[]
    unsupported=[]
    total=0
    with zipfile.ZipFile(snapshot) as archive:
        records=[entry for entry in archive.infolist() if entry.filename.endswith('.json')]
        if len(records)>10_000 or sum(entry.file_size for entry in records)>64*1024*1024:
            raise ValueError('advisory archive exceeds bound')
        for entry in records:
            if entry.file_size>1024*1024:
                raise ValueError('oversized advisory')
            row=json.loads(archive.read(entry))
            total+=1
            if row.get('withdrawn'):
                continue
            for affected in row.get('affected',[]):
                pkg=affected['package']
                if pkg.get('ecosystem')!='crates.io':
                    continue
                for version in by_name.get(pkg['name'],[]):
                    try:
                        matches=affected_version(version,affected)
                    except (KeyError,ValueError) as error:
                        unsupported.append(dict(advisory=row['id'],name=pkg['name'],version=version,reason=str(error)))
                        continue
                    if matches:
                        details=affected.get('database_specific',{})
                        findings.append(dict(advisory=row['id'],name=pkg['name'],version=version,
                            summary=row.get('summary'),informational=details.get('informational'),cvss=details.get('cvss'),
                            affects=affected.get('ecosystem_specific',{}).get('affects'),
                            target_resolved=(pkg['name'],version) in by_identity,
                            url=f'https://rustsec.org/advisories/{row["id"]}.html'))
    return dict(schema=1,lock_sha256=sha(lock_path),advisory_snapshot_sha256=sha(snapshot),
                target='x86_64-pc-windows-gnu',lock_packages=len(locked),registry_packages=len(registry),
                snapshot_advisories=total,inventory=inventory,findings=findings,unsupported_ranges=unsupported,
                classification='PRELIMINARY_REVIEW_REQUIRED')


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('manifest',type=Path)
    parser.add_argument('snapshot',type=Path)
    parser.add_argument('report',type=Path)
    args=parser.parse_args()
    report=scan(args.manifest,args.snapshot)
    with args.report.open('x',encoding='utf8') as output:
        json.dump(report,output,indent=2)
        output.write('\n')
    print(json.dumps({k:report[k] for k in ('lock_sha256','advisory_snapshot_sha256','lock_packages','registry_packages','snapshot_advisories','findings','unsupported_ranges','classification')},indent=2))


if __name__=='__main__':
    main()
