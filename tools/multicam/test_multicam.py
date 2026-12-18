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
            with self.assertRaises(ValueError):
                engine.export(root,self.cams,[{'name':'主剪','cuts':[[0,0]]}],self.cams[0]['video'],5,9)

    def test_waveform_sync_rounds_to_project_frames(self):
        cams=[dict(duration=10,video=dict(rateNum=r,rateDen=1),audio=True) for r in (25,50,25)]
        with patch.object(desk,'samples',return_value=object()),patch.object(desk,'lag',side_effect=[.43,-.01]):
            r=desk.sync_details(cams,0)
        self.assertEqual(r['offsets'],[0,.44,0.0])
        self.assertEqual(r['frames'],[0,11,0])
        self.assertEqual(r['residualFrames'],.25)
        self.assertEqual(r['residualMs'],10.0)
        with patch.object(desk,'samples',return_value=object()),patch.object(desk,'lag',side_effect=[.43,-.01]):
            self.assertEqual(desk.sync(cams,0),r['offsets'])
        with self.assertRaises(ValueError):desk.sync_details(cams,7)

    def test_prepare_snaps_offsets_to_project_frames(self):
        cams=[dict(c,duration=8) for c in (dict(video=dict(rateNum=25,rateDen=1),audio=True),dict(video=dict(rateNum=50,rateDen=1),audio=True),dict(video=dict(rateNum=25,rateDen=1),audio=True))]
        c,t,v=desk.prepare(cams,[0.02,0,-0.01],0)
        self.assertEqual([x['offset'] for x in c],[.04,0,0])
        self.assertAlmostEqual(t,7.96)
        self.assertEqual(v['rateNum'],25)
        cams4=[dict(duration=8,video=dict(rateNum=r,rateDen=1),audio=True) for r in (50,25,50,25)]
        c,t,v=desk.prepare(cams4,[0,.01,-.02,.029],0)
        self.assertEqual(v['rateNum'],50)
        self.assertEqual(min(x['offset'] for x in c),0)
        for o in [x['offset'] for x in c]+[t]:
            self.assertAlmostEqual(o*50,round(o*50),places=6)

    def test_cut_plan_frame_boundaries(self):
        cams=[dict(offset=0.04),dict(offset=0.0)]+[dict(offset=i/25) for i in range(7)]
        spans=engine.cut_plan(cams,[[0,0],[37,1],[149,8],[199,2]],200,25)
        self.assertEqual([(x['frame'],x['end'],x['camera']) for x in spans],[(0,37,0),(37,149,1),(149,199,8),(199,200,2)])
        for x in spans:
            self.assertAlmostEqual(x['start']*25,x['frame'],places=9)
            self.assertAlmostEqual((x['start']+x['length'])*25,x['end'],places=9)
            self.assertAlmostEqual(x['source'],x['start']+cams[x['camera']]['offset'],places=12)
        spans=engine.cut_plan(cams,[[0,0],[1,1],[2,2]],4,50)
        self.assertEqual([x['length'] for x in spans],[1/50,1/50,2/50])
        for bad in ([],[[1,0]],[[0,0],[200,1]],[[0,0],[10,9]]):
            with self.assertRaises(ValueError):engine.cut_plan(cams,bad,200,25)

    def test_save_reopen(self):
        with tempfile.TemporaryDirectory() as root,patch.object(desk,'ROOT',Path(root)):
            d=desk.Desk()
            self.assertIsNone(d.saved)
            d.saved={'tabs':[]}
            d.action('save',dict(tabs=[{'name':'主剪','cuts':[[0,0],[45,1]]}],active=0,lock_audio=False))
            self.assertEqual(desk.Desk().saved,d.saved)
            self.assertIs(d.saved['lock_audio'],False)
            d.action('save',dict(tabs=d.saved['tabs'],active=0,lock_audio=True))
            self.assertIs(desk.Desk().saved['lock_audio'],True)
            with self.assertRaises(ValueError):d.action('save',dict(tabs=[],active=0))
            with patch.object(desk,'pick_paths',return_value=[]):
                self.assertTrue(d.action('pick',{})['cancelled'])
            (Path(root)/'last.json').write_text('{"tabs":[{"name":"旧","cuts":[[0,0]]}],"active":0}',encoding='utf8')
            self.assertIs(desk.Desk().saved['lock_audio'],True)

if __name__=='__main__': unittest.main()
