#!/usr/bin/env python3
# Checks that the Desktop executable is installed with the required feature, so that
# an MSI installed with ADDLOCAL=MainProgram still contains podbag-desktop.exe.
import os
import unittest
import xml.etree.ElementTree as ET

WXS = os.path.join(os.path.dirname(os.path.abspath(__file__)), 'podbag-desktop.wxs')
NS = {'w': 'http://wixtoolset.org/schemas/v4/wxs'}


class DesktopExecutableFeatureTest(unittest.TestCase):
    def test_desktop_executable_is_in_required_feature(self):
        root = ET.parse(WXS).getroot()
        main = root.find('.//w:Feature[@Id="MainProgram"]', NS)
        self.assertIsNotNone(main, 'Feature MainProgram is missing')
        required = {ref.get('Id') for ref in main.findall('w:ComponentRef', NS)}
        self.assertIn('Path', required,
                      "'Path' not found in the required feature MainProgram: "
                      "podbag-desktop.exe would be skipped with ADDLOCAL=MainProgram")


if __name__ == '__main__':
    unittest.main()
