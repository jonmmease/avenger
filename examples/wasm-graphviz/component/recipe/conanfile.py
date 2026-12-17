from conan import ConanFile
from conan.tools.cmake import CMake, CMakeToolchain, cmake_layout
from conan.tools.files import get
class GraphvizDot(ConanFile):
    name = "graphviz-dot"
    version = "14.1.0"
    package_type = "static-library"
    settings = "os", "arch", "compiler", "build_type"
    exports_sources = "CMakeLists.txt", "config.h", "timing.c"
    def source(self):
        get(self, url="https://gitlab.com/api/v4/projects/4207231/packages/generic/graphviz-releases/14.1.0/graphviz-14.1.0.tar.xz",
            sha256="d532ed4bf1449d0cfa44a532d033a8894290fd2d990afbc2a29091abcd2d9cb3", destination="gv",strip_root=True)
    def layout(self):
        cmake_layout(self)
    def generate(self):
        CMakeToolchain(self).generate()
    def build(self):
        cm=CMake(self)
        cm.configure()
        cm.build()
    def package(self):
        CMake(self).install()
    def package_info(self):
        self.cpp_info.defines=["_WASI_EMULATED_SIGNAL"]
        self.cpp_info.libs=["gv_dot"]
        self.cpp_info.system_libs=["wasi-emulated-signal"]
        self.cpp_info.includedirs=["include","include/gvc","include/cgraph","include/cdt","include/common","include/pathplan"]
