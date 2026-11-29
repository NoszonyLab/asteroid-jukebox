add_library(asteroid-jukebox main.cpp)
set_target_properties(asteroid-jukebox PROPERTIES PREFIX "")

asteroid_app_qml_module(asteroid-jukebox
	main.qml
	Service.qml
	HomePage.qml
	PlayerPage.qml
	RowDelegate.qml
	StatePage.qml
	TracksPage.qml
)

target_link_libraries(
	asteroid-jukebox
	PUBLIC
		Asteroid::AsteroidApp6
)

install(
	TARGETS asteroid-jukebox
	DESTINATION ${CMAKE_INSTALL_LIBDIR}
)
