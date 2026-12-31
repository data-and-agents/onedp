# GrassClover data attribution

The input data is © 2019 Søren Skovsen, Aarhus University. The dataset is distributed under [CC BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0/).
See the [Aarhus University dataset page](https://vision.eng.au.dk/grass-clover-dataset/)
and the [AI Lab re-host](https://theailab.dk/grassclover-dataset/).
Preserve attribution and the license when sharing the data and share adaptations
under the same license. The downloader and pipeline code use Apache-2.0.

The biomass pipeline changes CSV encoding and delimiter, then derives a dry
clover percentage. The pipeline saves source identity in `source.json` and
retains this notice in each snapshot.

Søren Skovsen, Mads Dyrmann, Anders K. Mortensen, Morten S. Laursen, René Gislum,
Jørgen Eriksen, Sadaf Farkhani, Henrik Karstoft, and Rasmus N. Jørgensen. 2019.
*The GrassClover Image Dataset for Semantic and Hierarchical Species Understanding
in Agriculture*. Proceedings of the IEEE/CVF Conference on Computer Vision and
Pattern Recognition Workshops (CVPRW), June 2019. [Paper](https://openaccess.thecvf.com/content_CVPRW_2019/papers/CVPPP/Skovsen_The_GrassClover_Image_Dataset_for_Semantic_and_Hierarchical_Species_Understanding_CVPRW_2019_paper.pdf).
