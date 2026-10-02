import sys, runpy
sys.path.insert(0, 'rust/tests')
import qtstub  # noqa
g = runpy.run_path('builds/btf_viewer.py', run_name='v1_lib')
sys.stdout.write(g['dump_investigation'](open(sys.argv[1]).read()))
