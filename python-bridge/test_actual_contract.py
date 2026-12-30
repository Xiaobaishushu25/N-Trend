import datetime
import unittest
import pandas as pd
from test_tq_execution import bridge


class ActualContractTests(unittest.TestCase):
    def test_friday_night_belongs_to_monday(self):
        main = 'KQ.m@SHFE.bu'
        data = pd.DataFrame({'date':['2026-12-10','2026-12-11','2026-12-14','2026-12-15'],
                             main:['SHFE.bu2701']*2 + ['SHFE.bu2702']*2})
        self.assertEqual(bridge.contract_transitions(data, main, '2026-12-14'),
                         [('2026-12-11 18:00:00', 'bu2701', 'bu2702')])
        self.assertEqual(bridge.contract_transitions(data, main, '2026-12-11'), [])
        for t in ['2026-12-11 21:00','2026-12-12 00:30','2026-12-14 09:00']:
            self.assertEqual(bridge.contract_segment(data, main, 'SHFE.bu2702', t),
                             ('2026-12-14','2026-12-11 18:00:00'))
        with self.assertRaises(ValueError):
            bridge.contract_segment(data, main, 'SHFE.bu2703', '2026-12-14 09:30')
        with self.assertRaises(ValueError):
            bridge.contract_segment(data.iloc[2:], main, 'SHFE.bu2702', '2026-12-14 09:30')

    def test_clock_and_missing_minutes(self):
        frame = pd.DataFrame(dict(id=[4,5,6],datetime=[pd.Timestamp('2026-12-11 13:00:00').value+i*60_000_000_000 for i in range(3)],
                                  open=1.,high=2.,low=1.,close=2.,volume=3.,close_oi=4.))
        cut = datetime.datetime(2026,12,11,21,2,10)
        rows = bridge.contract_minutes(frame, cut)
        self.assertEqual([r[1] for r in rows],['2026-12-11 21:01:00','2026-12-11 21:02:00'])
        self.assertEqual(len(bridge.contract_minutes(frame.iloc[:2], cut)),1)
        frame.loc[1,'id']=9
        with self.assertRaises(ValueError):
            bridge.contract_minutes(frame, cut)
