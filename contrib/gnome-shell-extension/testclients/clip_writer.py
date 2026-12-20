#!/usr/bin/python3
# Another client process for test_clipboard.py: writes one string through the helper and exits.
import os, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from ptestlib import *
set_clipboard(sys.argv[1])
print('OK')
