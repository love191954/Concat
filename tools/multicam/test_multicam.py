import unittest
from pathlib import Path
import tempfile
from unittest.mock import patch
import numpy as np
import desk
import engine

class Multi(unittest.TestCase):
    def setUp(self):
        self.cams=[dict(duration=8,video=dict(rateNum=30,rateDen=1),audio=True) for _ in range(9)]

    def test_portable_project_root(self):
        with tempfile.TemporaryDirectory() as root, patch.dict(desk.os.environ, {"CONCAT_MULTI_ROOT": ""}):
            base=Path(root).resolve()
            with patch.object(desk, "EXE", base/"App"/"concat.exe"):
                self.assertEqual(desk.project_root(), Path.home()/"Videos"/"Concat Multicam")
                (base/"MulticamProjects").mkdir()
                self.assertEqual(desk.project_root(), base/"MulticamProjects")
                desk.os.environ["CONCAT_MULTI_ROOT"]=str(base/"custom")
                self.assertEqual(desk.project_root(), base/"custom")

    def test_audio_sync(self):
        a=np.random.default_rng(4).normal(size=18000)
        self.assertEqual(desk.lag(a,a[900:]*.2),-.45)
        self.assertEqual(desk.lag(a[900:],a),.45)
        with self.assertRaises(ValueError):desk.lag(a,a[::-1])

    def test_limits(self):
        for n in [2,4,5,9]:
            c,t,v=desk.prepare(self.cams[:n],[0]*(n-1)+[-.501],0)
            self.assertEqual(t,7.5)
            self.assertEqual(c[0]['offset'],.5)
            self.assertEqual(c[-1]['offset'],0)
        for offsets in [[0],[0]*10,[0,9],[0,float('nan')]]:
            with self.assertRaises(ValueError):desk.prepare(self.cams[:len(offsets)],offsets,0)

    def test_limits_before_project_creation(self):
        with tempfile.TemporaryDirectory() as root:
            for n in (0,51):
                with self.assertRaises(ValueError):engine.export(root,self.cams,[{}]*n,self.cams[0]['video'],5,0)

    def test_save_reopen(self):
        with tempfile.TemporaryDirectory() as root,patch.object(desk,'ROOT',Path(root)):
            d=desk.Desk()
            self.assertIsNone(d.saved)
            d.saved={'tabs':[]}
            d.action('save',dict(tabs=[{'name':'主剪','cuts':[[0,0],[45,1]]}],active=0))
            self.assertEqual(desk.Desk().saved,d.saved)
            with self.assertRaises(ValueError):d.action('save',dict(tabs=[],active=0))
            with patch.object(desk,'pick_paths',return_value=[]):
                self.assertTrue(d.action('pick',{})['cancelled'])

if __name__=='__main__': unittest.main()
