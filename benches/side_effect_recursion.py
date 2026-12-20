import subprocess, pathlib, statistics, tempfile
PROGRAM='''let counter = 0;
fn side(n: i64): i64 {
 if n <= 0 { return counter; }
 counter = counter + 1;
 return side(n - 1) + counter;
}
fn main() { let t = clock(); print(side(300)); print(clock()-t); }
'''
for mode in ['--backend=interpreter','--njit','--adesh-njit','aot']:
 with tempfile.TemporaryDirectory() as d:
  p=pathlib.Path(d)/'side.adesh'; p.write_text(PROGRAM)
  exe=['target/debug/adesh.exe','run',mode,'--quiet',str(p)]
  if mode=='aot':
   out=pathlib.Path(d)/'side.exe'; subprocess.run(['target/debug/adesh.exe','build','-O0','--debug',str(p),'-o',str(out)],check=True,capture_output=True); exe=[str(out)]
  vals=[]
  for _ in range(5):
   q=subprocess.run(exe,capture_output=True,text=True,timeout=30)
   vals.append((q.returncode,q.stdout.strip().splitlines()[-1] if q.stdout.strip() else 'STACK_OVERFLOW'))
  print(mode,vals)
